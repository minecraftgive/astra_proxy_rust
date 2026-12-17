use super::*;
use std::{
    io::{Read, Write},
    os::fd::AsRawFd,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

static ENV_LOCK: Mutex<()> = Mutex::new(());

#[derive(Default)]
struct RecordedCalls {
    routes_added: Vec<HelperRoute>,
    routes_deleted: Vec<HelperRoute>,
    proxy_batches: Vec<Vec<HelperProxyOp>>,
    dns_batches: Vec<Vec<HelperDnsOp>>,
    utun_specs: Vec<UtunSpec>,
}

struct MockHandlers {
    calls: Arc<Mutex<RecordedCalls>>,
    pipe_payload: &'static [u8],
}

impl MockHandlers {
    fn new() -> (Self, Arc<Mutex<RecordedCalls>>) {
        let calls = Arc::new(Mutex::new(RecordedCalls::default()));
        (
            Self {
                calls: Arc::clone(&calls),
                pipe_payload: b"utun-scm-rights-ok",
            },
            calls,
        )
    }
}

impl HelperHandlers for MockHandlers {
    fn open_utun(&self, spec: UtunSpec) -> io::Result<OpenedUtun> {
        let name = spec.name.clone().unwrap_or_else(|| "utun99".to_owned());
        let mtu = spec.mtu;
        self.calls.lock().unwrap().utun_specs.push(spec);

        let mut fds = [0i32; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let mut write_file = unsafe { std::fs::File::from_raw_fd(fds[1]) };
        write_file.write_all(self.pipe_payload)?;
        drop(write_file);

        Ok(OpenedUtun {
            name,
            mtu,
            fd: read_fd,
        })
    }

    fn apply_routes(&self, add: &[HelperRoute], delete: &[HelperRoute]) -> io::Result<()> {
        let mut calls = self.calls.lock().unwrap();
        calls.routes_added.extend(add.iter().cloned());
        calls.routes_deleted.extend(delete.iter().cloned());
        Ok(())
    }

    fn apply_system_proxy(&self, ops: &[HelperProxyOp]) -> io::Result<()> {
        self.calls.lock().unwrap().proxy_batches.push(ops.to_vec());
        Ok(())
    }

    fn apply_system_dns(&self, ops: &[HelperDnsOp]) -> io::Result<()> {
        self.calls.lock().unwrap().dns_batches.push(ops.to_vec());
        Ok(())
    }
}

struct TestDaemon {
    _dir: tempfile::TempDir,
    sock_path: PathBuf,
    shutdown: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
    calls: Arc<Mutex<RecordedCalls>>,
}

impl TestDaemon {
    fn start() -> Self {
        let dir = tempfile::TempDir::new().unwrap();
        let sock_path = dir.path().join("astra-helper.sock");
        let (handlers, calls) = MockHandlers::new();
        let listener = bind_daemon(&sock_path).unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_clone = Arc::clone(&shutdown);
        let handle = std::thread::spawn(move || {
            let _ = serve_daemon(listener, Arc::new(handlers), Some(shutdown_clone));
        });
        Self {
            _dir: dir,
            sock_path,
            shutdown,
            handle: Some(handle),
            calls,
        }
    }
}

impl Drop for TestDaemon {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[test]
fn ping_and_availability_probe_in_tempdir() {
    let _guard = ENV_LOCK.lock().unwrap();
    let daemon = TestDaemon::start();

    std::env::set_var(SOCKET_ENV_VAR, &daemon.sock_path);
    invalidate_availability_cache();

    let started = Instant::now();
    assert!(is_available(), "running mock helper should be available");
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "availability probe took {:?}",
        started.elapsed()
    );

    let mut client = HelperClient::connect().unwrap();
    let (version, pid) = client.ping().unwrap();
    assert_eq!(version, PROTOCOL_VERSION);
    assert_eq!(pid, std::process::id());

    // Missing socket reports unavailable quickly.
    let missing = daemon._dir.path().join("does-not-exist.sock");
    std::env::set_var(SOCKET_ENV_VAR, &missing);
    invalidate_availability_cache();
    let miss_started = Instant::now();
    assert!(!is_available(), "missing socket must report unavailable");
    assert!(miss_started.elapsed() < Duration::from_millis(50));

    std::env::remove_var(SOCKET_ENV_VAR);
    invalidate_availability_cache();
}

#[test]
fn scm_rights_fd_passing_via_open_utun() {
    let daemon = TestDaemon::start();
    let mut client = HelperClient::connect_at(&daemon.sock_path, Duration::from_secs(2)).unwrap();

    let opened = client
        .open_utun(UtunSpec {
            name: Some("utun42".into()),
            address: Ipv4Addr::new(198, 18, 0, 1),
            netmask: Ipv4Addr::new(255, 255, 0, 0),
            destination: None,
            ipv6: Some((Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 1), 64)),
            mtu: 1500,
        })
        .unwrap();

    assert_eq!(opened.name, "utun42");
    assert_eq!(opened.mtu, 1500);

    // Verify FD_CLOEXEC was applied on the received descriptor.
    let flags = unsafe { libc::fcntl(opened.fd.as_raw_fd(), libc::F_GETFD) };
    assert!(flags >= 0 && (flags & libc::FD_CLOEXEC) != 0);

    // Read the payload written on the server side of the passed pipe fd.
    let mut file = std::fs::File::from(opened.fd);
    let mut payload = Vec::new();
    file.read_to_end(&mut payload).unwrap();
    assert_eq!(payload, b"utun-scm-rights-ok");
}

#[test]
fn session_lease_auto_rollback_on_client_eof() {
    let daemon = TestDaemon::start();

    let r1 = HelperRoute {
        cidr: "1.1.1.1/32".into(),
        interface: Some("utun9".into()),
        gateway: None,
    };
    let r2 = HelperRoute {
        cidr: "8.8.8.8/32".into(),
        interface: Some("utun9".into()),
        gateway: None,
    };
    let proxy_apply = vec![HelperProxyOp::SetWebProxy {
        service: "Wi-Fi".into(),
        host: "127.0.0.1".into(),
        port: 7890,
    }];
    let proxy_restore = vec![HelperProxyOp::SetWebProxyState {
        service: "Wi-Fi".into(),
        enabled: false,
    }];
    let dns_apply = vec![HelperDnsOp::SetDnsServers {
        service: "Wi-Fi".into(),
        servers: vec!["198.18.0.2".into()],
    }];
    let dns_restore = vec![HelperDnsOp::SetDnsServers {
        service: "Wi-Fi".into(),
        servers: vec!["Empty".into()],
    }];

    {
        let mut client =
            HelperClient::connect_at(&daemon.sock_path, Duration::from_secs(2)).unwrap();
        client
            .apply_routes(vec![r1.clone(), r2.clone()], Vec::new())
            .unwrap();
        client
            .apply_system_proxy(proxy_apply.clone(), proxy_restore.clone())
            .unwrap();
        client
            .apply_system_dns(dns_apply.clone(), dns_restore.clone())
            .unwrap();
        // Drop client abruptly without calling restore/delete (simulating crash/SIGKILL).
    }

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let calls = daemon.calls.lock().unwrap();
        if calls.routes_deleted.len() == 2
            && calls.proxy_batches.len() == 2
            && calls.dns_batches.len() == 2
        {
            assert_eq!(calls.routes_deleted, vec![r2.clone(), r1.clone()]);
            assert_eq!(calls.proxy_batches[0], proxy_apply);
            assert_eq!(calls.proxy_batches[1], proxy_restore);
            assert_eq!(calls.dns_batches[0], dns_apply);
            assert_eq!(calls.dns_batches[1], dns_restore);
            break;
        }
        drop(calls);
        assert!(
            Instant::now() < deadline,
            "timed out waiting for EOF session rollback"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn explicit_restore_prevents_duplicate_rollback_on_disconnect() {
    let daemon = TestDaemon::start();
    let r1 = HelperRoute {
        cidr: "198.18.0.2/32".into(),
        interface: Some("utun7".into()),
        gateway: None,
    };
    let proxy_apply = vec![HelperProxyOp::SetWebProxyState {
        service: "Wi-Fi".into(),
        enabled: true,
    }];
    let proxy_restore = vec![HelperProxyOp::SetWebProxyState {
        service: "Wi-Fi".into(),
        enabled: false,
    }];
    let dns_apply = vec![HelperDnsOp::SetDnsServers {
        service: "Wi-Fi".into(),
        servers: vec!["198.18.0.2".into()],
    }];
    let dns_restore = vec![HelperDnsOp::SetDnsServers {
        service: "Wi-Fi".into(),
        servers: vec!["Empty".into()],
    }];

    {
        let mut client =
            HelperClient::connect_at(&daemon.sock_path, Duration::from_secs(2)).unwrap();
        client.apply_routes(vec![r1.clone()], Vec::new()).unwrap();
        client
            .apply_system_proxy(proxy_apply, proxy_restore)
            .unwrap();
        client.apply_system_dns(dns_apply, dns_restore).unwrap();

        // Explicit clean teardown.
        client.restore_system_dns(None).unwrap();
        client.restore_system_proxy(None).unwrap();
        client.apply_routes(Vec::new(), vec![r1.clone()]).unwrap();
    }

    std::thread::sleep(Duration::from_millis(80));
    let calls = daemon.calls.lock().unwrap();
    assert_eq!(calls.routes_deleted.len(), 1);
    assert_eq!(calls.proxy_batches.len(), 2);
    assert_eq!(calls.dns_batches.len(), 2);
}

#[test]
fn route_validation_rejects_malicious_inputs() {
    assert!(validate_route(&HelperRoute {
        cidr: "10.0.0.0/8".into(),
        interface: Some("utun3".into()),
        gateway: None,
    })
    .is_ok());

    assert!(validate_route(&HelperRoute {
        cidr: "2001:db8::/32".into(),
        interface: None,
        gateway: Some(IpAddr::V6("fe80::1".parse().unwrap())),
    })
    .is_ok());

    let bad_routes = [
        // Flag injection / metacharacters
        HelperRoute {
            cidr: "-net".into(),
            interface: Some("utun3".into()),
            gateway: None,
        },
        HelperRoute {
            cidr: "10.0.0.1/32;rm -rf /".into(),
            interface: Some("utun3".into()),
            gateway: None,
        },
        // Out of range prefix
        HelperRoute {
            cidr: "10.0.0.1/33".into(),
            interface: Some("utun3".into()),
            gateway: None,
        },
        // Bad interface
        HelperRoute {
            cidr: "10.0.0.1/32".into(),
            interface: Some("-interface".into()),
            gateway: None,
        },
        HelperRoute {
            cidr: "10.0.0.1/32".into(),
            interface: Some("en0;id".into()),
            gateway: None,
        },
        // Missing both interface and gateway
        HelperRoute {
            cidr: "10.0.0.1/32".into(),
            interface: None,
            gateway: None,
        },
        // Unspecified gateway
        HelperRoute {
            cidr: "10.0.0.1/32".into(),
            interface: None,
            gateway: Some(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
        },
        // Address family mismatch
        HelperRoute {
            cidr: "10.0.0.1/32".into(),
            interface: None,
            gateway: Some(IpAddr::V6("fe80::1".parse().unwrap())),
        },
    ];
    for route in bad_routes {
        assert!(
            validate_route(&route).is_err(),
            "expected route to be rejected: {route:?}"
        );
    }
}

#[test]
fn peer_auth_enforces_login_uid_and_bundle_boundary() {
    let helper_exe = Path::new("/Applications/Astra.app/Contents/Helpers/astra-helper");
    let valid_peer = PeerInfo {
        uid: 501,
        gid: 20,
        pid: 1234,
        binary_path: Some(PathBuf::from(
            "/Applications/Astra.app/Contents/MacOS/astra-core",
        )),
    };
    assert!(validate_peer_for_helper(&valid_peer, 0, Some(helper_exe), false).is_ok());

    let daemon_uid_peer = PeerInfo {
        uid: 200,
        ..valid_peer.clone()
    };
    assert!(validate_peer_for_helper(&daemon_uid_peer, 0, Some(helper_exe), false).is_err());

    let outside_bundle_peer = PeerInfo {
        binary_path: Some(PathBuf::from("/tmp/rogue-client")),
        ..valid_peer.clone()
    };
    assert!(validate_peer_for_helper(&outside_bundle_peer, 0, Some(helper_exe), false).is_err());

    let unknown_bin_peer = PeerInfo {
        binary_path: None,
        ..valid_peer.clone()
    };
    assert!(validate_peer_for_helper(&unknown_bin_peer, 0, Some(helper_exe), false).is_err());

    // Rootless test mode restricts to same UID.
    assert!(validate_peer_for_helper(&valid_peer, 501, Some(helper_exe), true).is_ok());
    assert!(validate_peer_for_helper(&valid_peer, 502, Some(helper_exe), true).is_err());
}

#[test]
fn proxy_and_dns_ops_roundtrip_networksetup_args() {
    let proxy_ops = vec![
        HelperProxyOp::SetWebProxy {
            service: "Wi-Fi".into(),
            host: "127.0.0.1".into(),
            port: 7890,
        },
        HelperProxyOp::SetSecureWebProxy {
            service: "Wi-Fi".into(),
            host: "127.0.0.1".into(),
            port: 7890,
        },
        HelperProxyOp::SetSocksFirewallProxy {
            service: "Wi-Fi".into(),
            host: "127.0.0.1".into(),
            port: 7891,
        },
        HelperProxyOp::SetWebProxyState {
            service: "Wi-Fi".into(),
            enabled: false,
        },
        HelperProxyOp::SetAutoProxyState {
            service: "Wi-Fi".into(),
            enabled: false,
        },
        HelperProxyOp::SetProxyAutoDiscovery {
            service: "Wi-Fi".into(),
            enabled: false,
        },
    ];
    for op in proxy_ops {
        validate_proxy_op(&op).unwrap();
        let argv = op.to_networksetup_args();
        assert_eq!(HelperProxyOp::from_networksetup_args(&argv), Some(op));
    }

    let dns_ops = vec![
        HelperDnsOp::SetDnsServers {
            service: "Wi-Fi".into(),
            servers: vec!["198.18.0.2".into()],
        },
        HelperDnsOp::SetDnsServers {
            service: "Wi-Fi".into(),
            servers: vec!["Empty".into()],
        },
        HelperDnsOp::SetSearchDomains {
            service: "Wi-Fi".into(),
            domains: vec!["astra.internal".into()],
        },
    ];
    for op in dns_ops {
        validate_dns_op(&op).unwrap();
        let argv = op.to_networksetup_args();
        assert_eq!(HelperDnsOp::from_networksetup_args(&argv), Some(op));
    }
}
