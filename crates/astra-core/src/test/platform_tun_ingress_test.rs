use super::*;
use futures_util::{SinkExt, StreamExt};
use std::{net::Ipv6Addr, time::Duration};

fn syn(destination: &str, port: u16) -> Vec<u8> {
    let mut packet = Vec::new();
    etherparse::PacketBuilder::ipv6(
        "fe80::1".parse::<Ipv6Addr>().unwrap().octets(),
        destination.parse::<Ipv6Addr>().unwrap().octets(),
        64,
    )
    .tcp(port, 53, 1, 65535)
    .syn()
    .write(&mut packet, &[])
    .unwrap();
    packet
}

#[cfg(any(windows, target_os = "linux"))]
fn owned_packet(network: Network, source: SocketAddr, destination: SocketAddr) -> Vec<u8> {
    let builder = match (source.ip(), destination.ip()) {
        (std::net::IpAddr::V4(source), std::net::IpAddr::V4(destination)) => {
            etherparse::PacketBuilder::ipv4(source.octets(), destination.octets(), 64)
        }
        (std::net::IpAddr::V6(source), std::net::IpAddr::V6(destination)) => {
            etherparse::PacketBuilder::ipv6(source.octets(), destination.octets(), 64)
        }
        _ => panic!("IP family mismatch"),
    };
    let mut packet = Vec::new();
    match network {
        Network::Tcp => builder
            .tcp(source.port(), destination.port(), 1, 65535)
            .syn()
            .write(&mut packet, &[])
            .unwrap(),
        Network::Udp => builder
            .udp(source.port(), destination.port())
            .write(&mut packet, b"query")
            .unwrap(),
    }
    packet
}

#[cfg(any(windows, target_os = "linux"))]
#[tokio::test]
async fn own_tcp_and_udp_are_excluded_at_raw_ingress_for_both_ip_families() {
    let mut exclusion = SelfExclusion::default();
    for address in ["127.0.0.1:0", "[::1]:0"] {
        let listener = tokio::net::TcpListener::bind(address).await.unwrap();
        let destination = listener.local_addr().unwrap();
        let client = tokio::net::TcpStream::connect(destination).await.unwrap();
        let (_server, _) = listener.accept().await.unwrap();
        let udp = tokio::net::UdpSocket::bind(address).await.unwrap();
        // Ingress uses the shared owner snapshot (100 ms on Windows) and
        // never dumps the table per packet; let it catch up.
        tokio::time::sleep(Duration::from_millis(150)).await;
        let packet = owned_packet(Network::Tcp, client.local_addr().unwrap(), destination);
        assert!(exclusion.excludes(&packet).await);
        let packet = owned_packet(Network::Udp, udp.local_addr().unwrap(), destination);
        for _ in 0..4 {
            assert!(exclusion.excludes(&packet).await);
        }
        // Positive PID matches are deliberately not cached across port reuse.
        assert!(exclusion.udp_allowed.is_empty());
        let unknown = owned_packet(
            Network::Udp,
            "203.0.113.1:12345".parse().unwrap(),
            "203.0.113.2:53".parse().unwrap(),
        );
        assert!(!exclusion.excludes(&unknown).await);
        assert!(!exclusion.excludes(&unknown).await);
        assert_eq!(exclusion.udp_allowed.len(), 1);
        exclusion.udp_allowed.clear();
    }
}

#[test]
fn link_local_requires_egress_but_global_and_ula_remain_supported() {
    for destination in ["fe80::123", "febf::123"] {
        let packet = syn(destination, 50000);
        assert!(!accepts(&packet, false));
        assert!(accepts(&packet, true));
        // TCP and UDP use the same IP-level protection.
        let packet = {
            let mut packet = packet;
            packet[6] = 17;
            packet
        };
        assert!(!accepts(&packet, false));
    }
    for destination in ["2001:db8::123", "fd00::123", "::1"] {
        assert!(accepts(&syn(destination, 50000), false));
    }
    assert!(!accepts(&[0x60], false));
}

#[tokio::test]
async fn tcp_syn_retries_and_connection_churn_have_bounded_allocations() {
    let (stack, runner, _, tcp) = netstack_smoltcp::StackBuilder::default()
        .enable_tcp(true)
        .tcp_socket_limit(4)
        .tcp_recv_buffer_size(4096)
        .tcp_send_buffer_size(4096)
        .build()
        .unwrap();
    let runner = tokio::spawn(runner.unwrap());
    let (mut sink, mut packets) = stack.split();
    let drain = tokio::spawn(async move { while packets.next().await.is_some() {} });
    let mut tcp = tcp.unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        // Repeat full capacity/drop cycles: slots must be reclaimed promptly,
        // even for connections that never complete the TCP handshake.
        for round in 0..32u16 {
            let mut streams = Vec::new();
            for offset in 0..4 {
                let packet = syn("2001:db8::2", 40000 + round * 8 + offset);
                sink.send(packet.clone()).await.unwrap();
                streams.push(tcp.next().await.unwrap());
                for _ in 0..32 {
                    sink.send(packet.clone()).await.unwrap();
                }
            }
            // Distinct excess SYNs must also be rejected before allocation.
            for offset in 4..8 {
                sink.send(syn("2001:db8::2", 40000 + round * 8 + offset))
                    .await
                    .unwrap();
            }
            assert!(
                tokio::time::timeout(Duration::from_millis(20), tcp.next())
                    .await
                    .is_err(),
                "retransmission or capacity overflow allocated another socket"
            );
            drop(streams);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("dropped TCP sockets must release capacity promptly");
    runner.abort();
    drain.abort();
}

#[tokio::test]
async fn link_local_syn_burst_is_filtered_before_tcp_stream_allocation() {
    // Real smoltcp listener, no privileged adapter or external network.
    // Hold accepted streams to reproduce the allocation behind a recapture burst.
    for protected in [false, true] {
        let (mut stack, runner, _, tcp) = netstack_smoltcp::StackBuilder::default()
            .enable_tcp(true)
            .enable_udp(false)
            .enable_icmp(false)
            .tcp_recv_buffer_size(256 * 1024)
            .tcp_send_buffer_size(256 * 1024)
            .build()
            .unwrap();
        let runner = tokio::spawn(runner.unwrap());
        let mut tcp = tcp.unwrap();
        let mut streams = Vec::new();
        let mut admitted = 0;
        for port in 50000..50032 {
            let packet = syn("fe80::123", port);
            if !protected || accepts(&packet, false) {
                stack.send(packet).await.unwrap();
                streams.push(
                    tokio::time::timeout(Duration::from_secs(3), tcp.next())
                        .await
                        .unwrap()
                        .unwrap(),
                );
                admitted += 1;
            }
        }
        assert_eq!(admitted, if protected { 0 } else { 32 });
        if protected {
            assert!(tokio::time::timeout(Duration::from_millis(50), tcp.next())
                .await
                .is_err());
        }
        runner.abort();
    }
}

#[test]
fn self_exclusion_fast_path_skips_non_syn_tcp_and_preserves_syn_udp_and_fragments() {
    use std::net::Ipv4Addr;

    let build_v4_tcp = |syn: bool, ack: bool| -> Vec<u8> {
        let mut packet = Vec::new();
        let mut builder = etherparse::PacketBuilder::ipv4([10, 0, 0, 1], [1, 1, 1, 1], 64)
            .tcp(40000, 443, 1, 65535);
        if syn {
            builder = builder.syn();
        }
        if ack {
            builder = builder.ack(1);
        }
        builder.write(&mut packet, b"data").unwrap();
        packet
    };

    // IPv4 TCP: only pure SYN passes fast-path.
    assert!(might_need_self_exclusion(&build_v4_tcp(true, false)));
    assert!(!might_need_self_exclusion(&build_v4_tcp(true, true)));
    assert!(!might_need_self_exclusion(&build_v4_tcp(false, true)));
    assert!(!might_need_self_exclusion(&build_v4_tcp(false, false)));

    // IPv4 fragment is rejected by fast-path (matches etherparse transport=None).
    let mut fragmented = build_v4_tcp(true, false);
    fragmented[6] |= 0x20; // MF bit
    assert!(!might_need_self_exclusion(&fragmented));

    // IPv4 UDP passes fast-path.
    let mut v4_udp = Vec::new();
    etherparse::PacketBuilder::ipv4(
        Ipv4Addr::new(10, 0, 0, 1).octets(),
        Ipv4Addr::new(8, 8, 8, 8).octets(),
        64,
    )
    .udp(50000, 53)
    .write(&mut v4_udp, b"q")
    .unwrap();
    assert!(might_need_self_exclusion(&v4_udp));

    // IPv4 ICMP is skipped.
    let mut v4_icmp = Vec::new();
    etherparse::PacketBuilder::ipv4([10, 0, 0, 1], [8, 8, 8, 8], 64)
        .icmpv4_echo_request(1, 1)
        .write(&mut v4_icmp, b"ping")
        .unwrap();
    assert!(!might_need_self_exclusion(&v4_icmp));

    // IPv6 TCP: pure SYN passes, ACK and SYN-ACK skip.
    let v6_syn = syn("2001:db8::2", 40000);
    assert!(might_need_self_exclusion(&v6_syn));
    let mut v6_syn_ack = v6_syn.clone();
    v6_syn_ack[53] |= 0x10;
    assert!(!might_need_self_exclusion(&v6_syn_ack));
    let mut v6_ack = v6_syn.clone();
    v6_ack[53] = 0x10;
    assert!(!might_need_self_exclusion(&v6_ack));

    // IPv6 UDP passes fast-path.
    let mut v6_udp = Vec::new();
    etherparse::PacketBuilder::ipv6(
        "2001:db8::1".parse::<Ipv6Addr>().unwrap().octets(),
        "2001:db8::2".parse::<Ipv6Addr>().unwrap().octets(),
        64,
    )
    .udp(50000, 53)
    .write(&mut v6_udp, b"q")
    .unwrap();
    assert!(might_need_self_exclusion(&v6_udp));

    // IPv6 ICMPv6 is skipped.
    let mut v6_icmp = Vec::new();
    etherparse::PacketBuilder::ipv6(
        "2001:db8::1".parse::<Ipv6Addr>().unwrap().octets(),
        "2001:db8::2".parse::<Ipv6Addr>().unwrap().octets(),
        64,
    )
    .icmpv6_echo_request(1, 1)
    .write(&mut v6_icmp, b"ping")
    .unwrap();
    assert!(!might_need_self_exclusion(&v6_icmp));

    // Truncated / empty packets never panic and return false.
    assert!(!might_need_self_exclusion(&[]));
    assert!(!might_need_self_exclusion(&[0x45; 10]));
    assert!(!might_need_self_exclusion(&[0x60; 20]));
}
