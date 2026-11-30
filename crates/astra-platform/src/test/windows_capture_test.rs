use super::*;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::process::Command;
use std::time::Duration;

#[test]
fn child_connect() {
    let Some(tcp) = std::env::var_os("ASTRA_NETFILTER_TEST_TCP") else {
        return;
    };
    let endpoint: SocketAddr = tcp.to_str().unwrap().parse().unwrap();
    let udp_ports = std::env::var("ASTRA_NETFILTER_TEST_UDP").unwrap();
    let peers: Vec<SocketAddr> = udp_ports.split(',').map(|s| s.parse().unwrap()).collect();
    let blocked = std::env::var("ASTRA_NETFILTER_TEST_EXPECT").unwrap() == "block";
    let tcp = TcpStream::connect_timeout(&endpoint, Duration::from_secs(3));
    if blocked {
        tcp.expect_err("blocked TCP connected to the listener");
    } else {
        tcp.unwrap();
    }
    // Winsock can accept a UDP send before ALE drops its datagram. The
    // receiving sockets in the parent verify actual delivery for every probe.
    let check_udp = |result: io::Result<()>| match result {
        Err(_) if blocked => (),
        other => other.unwrap(),
    };
    let bind = if endpoint.is_ipv4() {
        "127.0.0.1:0"
    } else {
        "[::1]:0"
    };
    let connected = UdpSocket::bind(bind).unwrap();
    check_udp(
        connected
            .connect(peers[0])
            .and_then(|_| connected.send(b"connected").map(drop)),
    );
    let socket = UdpSocket::bind(bind).unwrap();
    for peer in peers {
        check_udp(socket.send_to(b"sendto", peer).map(drop));
    }
}

#[test]
#[ignore = "requires an available running netfilter2 driver on Windows and an adjacent nfapi.dll"]
fn native_netfilter_block() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let mut binaries = Vec::new();
    for name in ["selected", "control"] {
        let directory = root.path().join(name);
        std::fs::create_dir(&directory)?;
        let path = directory.join("client.exe");
        std::fs::copy(std::env::current_exe()?, &path)?;
        binaries.push(path);
    }
    for ip in [
        IpAddr::from([127, 0, 0, 1]),
        IpAddr::from(std::net::Ipv6Addr::LOCALHOST),
    ] {
        let tcp = TcpListener::bind((ip, 0))?;
        let first = UdpSocket::bind((ip, 0))?;
        let second = UdpSocket::bind((ip, 0))?;
        let probe = |path: &Path, expect: &str| -> io::Result<()> {
            let status = Command::new(path)
                .args([
                    "--exact",
                    "process_routing::windows::tests::child_connect",
                    "--nocapture",
                ])
                .env("ASTRA_NETFILTER_TEST_TCP", tcp.local_addr()?.to_string())
                .env(
                    "ASTRA_NETFILTER_TEST_UDP",
                    format!("{},{}", first.local_addr()?, second.local_addr()?),
                )
                .env("ASTRA_NETFILTER_TEST_EXPECT", expect)
                .status()?;
            assert!(status.success());
            let mut body = [0; 32];
            for (socket, expected) in [
                (&first, vec![b"connected".as_slice(), b"sendto"]),
                (&second, vec![b"sendto".as_slice()]),
            ] {
                if expect == "block" {
                    socket.set_read_timeout(Some(Duration::from_millis(200)))?;
                    let error = socket
                        .recv_from(&mut body)
                        .expect_err("blocked UDP reached the receiver");
                    assert!(
                        matches!(
                            error.kind(),
                            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                        ),
                        "{error}"
                    );
                } else {
                    socket.set_read_timeout(Some(Duration::from_secs(3)))?;
                    let mut received = Vec::new();
                    for _ in &expected {
                        let (n, _) = socket.recv_from(&mut body)?;
                        received.push(body[..n].to_vec());
                    }
                    received.sort();
                    assert_eq!(received, expected);
                }
            }
            Ok(())
        };
        let (lease, _input) = netfilter::Capture::open(vec![netfilter::Rule {
            path: binaries[0].clone(),
            binding: 0,
            tcp_port: None,
        }])?;
        probe(&binaries[0], "block")?;
        probe(&binaries[1], "allow")?;
        drop(lease);
        probe(&binaries[0], "allow")?;
    }
    Ok(())
}

#[test]
fn tcp_child() {
    let Ok(endpoint) = std::env::var("ASTRA_NETFILTER_TCP_DESTINATION") else {
        return;
    };
    let mut stream =
        TcpStream::connect_timeout(&endpoint.parse().unwrap(), Duration::from_secs(3)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream.write_all(b"probe").unwrap();
    let mut response = [0; 5];
    stream.read_exact(&mut response).unwrap();
    assert_eq!(response, *b"probe");
}

#[test]
#[ignore = "requires an available running netfilter2 driver on Windows and an adjacent nfapi.dll"]
fn native_netfilter_tcp_redirect() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let mut programs = Vec::new();
    for dir in ["bound", "control"] {
        let path = root.path().join(dir).join("client.exe");
        std::fs::create_dir(path.parent().unwrap())?;
        std::fs::copy(std::env::current_exe()?, &path)?;
        programs.push(path);
    }
    for ip in [
        IpAddr::from([127, 0, 0, 1]),
        IpAddr::from(std::net::Ipv6Addr::LOCALHOST),
    ] {
        let destination = TcpListener::bind((ip, 0))?;
        let broker = TcpListener::bind((ip, 0))?;
        broker.set_nonblocking(true)?;
        destination.set_nonblocking(true)?;
        let (redirector, _input) = netfilter::Capture::open(vec![netfilter::Rule {
            path: programs[0].clone(),
            binding: 0,
            tcp_port: Some(broker.local_addr()?.port()),
        }])?;
        let probe = |path: &Path, capture: Option<&netfilter::Capture>| -> io::Result<()> {
            let intended = destination.local_addr()?;
            let mut child = Command::new(path)
                .args([
                    "--exact",
                    "process_routing::windows::tests::tcp_child",
                    "--nocapture",
                ])
                .env("ASTRA_NETFILTER_TCP_DESTINATION", intended.to_string())
                .spawn()?;
            let deadline = std::time::Instant::now() + Duration::from_secs(8);
            let mut served = false;
            loop {
                for (listener, redirected) in [(&broker, true), (&destination, false)] {
                    match listener.accept() {
                        Ok((mut stream, peer)) => {
                            assert_eq!(
                                redirected,
                                capture.is_some(),
                                "unexpected listener for {}",
                                path.display()
                            );
                            stream.set_nonblocking(false)?;
                            stream.set_read_timeout(Some(Duration::from_secs(3)))?;
                            if redirected {
                                let context = capture
                                    .unwrap()
                                    .take_tcp(0, peer, stream.local_addr()?)
                                    .ok_or(io::ErrorKind::NotFound)?;
                                assert_eq!(context.destination, intended);
                                assert_eq!(context.source_pid, child.id());
                            }
                            let mut bytes = [0; 5];
                            stream.read_exact(&mut bytes)?;
                            stream.write_all(&bytes)?;
                            served = true;
                        }
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                        Err(error) => return Err(error),
                    }
                }
                if let Some(status) = child.try_wait()? {
                    assert!(status.success() && served);
                    return Ok(());
                }
                if std::time::Instant::now() >= deadline {
                    child.kill()?;
                    child.wait()?;
                    return Err(io::ErrorKind::TimedOut.into());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        probe(&programs[0], Some(&redirector))?;
        probe(&programs[1], None)?;
        drop(redirector);
        probe(&programs[0], None)?;
    }
    Ok(())
}

#[test]
fn udp_reply_child() -> io::Result<()> {
    let Ok(peers) = std::env::var("ASTRA_NETFILTER_REPLY_PEERS") else {
        return Ok(());
    };
    let mut failures = Vec::new();
    for peer in peers
        .split(',')
        .map(|addr| addr.parse::<SocketAddr>().unwrap())
    {
        for connected in [false, true] {
            for wildcard in [false, true] {
                let ip = if !wildcard {
                    peer.ip()
                } else if peer.is_ipv4() {
                    IpAddr::from([0; 4])
                } else {
                    IpAddr::from(std::net::Ipv6Addr::UNSPECIFIED)
                };
                let probe = format!("to={peer},bind={ip},connected={connected}");
                let socket = UdpSocket::bind((ip, 0))?;
                socket.set_read_timeout(Some(Duration::from_secs(2)))?;
                if connected {
                    socket.connect(peer)?;
                    socket.send(probe.as_bytes())?;
                } else {
                    socket.send_to(probe.as_bytes(), peer)?;
                }
                let mut buffer = [0; 128];
                match socket.recv_from(&mut buffer) {
                    Ok((n, addr)) if addr == peer && buffer[..n] == *probe.as_bytes() => {}
                    other => failures.push(format!("{probe}, received={other:?}")),
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

#[tokio::test]
#[ignore = "requires an available running netfilter2 driver on Windows and an adjacent nfapi.dll"]
async fn native_netfilter_udp_reply() -> io::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("udp-client.exe");
    std::fs::copy(std::env::current_exe()?, &path)?;
    // A UDP connect only asks Winsock for a route. All probe data targets a
    // socket on this host, with an assigned unicast address as the reply source.
    let interface_peer = |bind: &str, route: &str| -> io::Result<UdpSocket> {
        let probe = UdpSocket::bind(bind)?;
        probe.connect(route)?;
        UdpSocket::bind((probe.local_addr()?.ip(), 0))
    };
    let mut destinations = vec![interface_peer("0.0.0.0:0", "192.0.2.1:9")?];
    if let Ok(v6) = interface_peer("[::]:0", "[2001:db8::1]:9") {
        destinations.push(v6);
    }
    let peers: io::Result<Vec<_>> = destinations
        .iter()
        .map(|s| Ok(s.local_addr()?.to_string()))
        .collect();
    // Neither destination sends a reply. Only injection into the captured
    // endpoint can deliver the echoed payload with the correct source address.
    let (_capture, mut datagrams) = netfilter::Capture::open(vec![netfilter::Rule {
        path: path.clone(),
        binding: 7,
        tcp_port: Some(1),
    }])?;
    let mut child = tokio::process::Command::new(path)
        .args([
            "--exact",
            "process_routing::windows::tests::udp_reply_child",
            "--nocapture",
        ])
        .env("ASTRA_NETFILTER_REPLY_PEERS", peers?.join(","))
        .kill_on_drop(true)
        .spawn()?;
    let mut count = 0;
    let deadline = tokio::time::sleep(Duration::from_secs(30));
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            Some(packet) = datagrams.recv() => {
                assert_eq!(packet.binding, 7);
                packet.reply.send(&packet.bytes)?;
                count += 1;
            }
            status = child.wait() => {
                assert!(status?.success(), "application did not receive all replies, captured {count}");
                assert_eq!(count, destinations.len() * 4);
                return Ok(());
            }
            _ = &mut deadline => return Err(io::ErrorKind::TimedOut.into()),
        }
    }
}
