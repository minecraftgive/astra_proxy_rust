//! Exercise real core CLI, route explanations, logging thresholds, rejection, and reload.
use astra_ipc::control;
use astra_model::{Inbound, Network, ProcessInfo, RouteAction, RouteRequest, Target};
use std::{path::PathBuf, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn request(host: &str) -> RouteRequest {
    RouteRequest {
        destination_ip: None,
        target: Target {
            host: host.into(),
            port: 443,
        },
        network: Network::Udp,
        inbound: Inbound::Tun,
        process: Some(ProcessInfo {
            pid: 88,
            name: "browser.exe".into(),
            path: "C:\\Apps\\browser.exe".into(),
        }),
    }
}

async fn socks5_connect(proxy_port: u16, host: &str, port: u16) -> u8 {
    let mut stream = TcpStream::connect(("127.0.0.1", proxy_port)).await.unwrap();
    stream.write_all(&[5, 1, 0]).await.unwrap();
    let mut greeting = [0; 2];
    stream.read_exact(&mut greeting).await.unwrap();
    assert_eq!(greeting, [5, 0]);
    let mut req = Vec::with_capacity(7 + host.len());
    req.extend_from_slice(&[5, 1, 0, 3, host.len() as u8]);
    req.extend_from_slice(host.as_bytes());
    req.extend_from_slice(&port.to_be_bytes());
    stream.write_all(&req).await.unwrap();
    let mut reply = [0; 10];
    stream.read_exact(&mut reply).await.unwrap();
    reply[1]
}

#[tokio::test]
async fn every_route_explanation_and_proxy_flow_has_correlated_decision_and_audit_logs() {
    for level in ["route", "info"] {
        let temp =
            Temp(std::env::temp_dir().join(format!("astra-audit-{}-{level}", std::process::id())));
        std::fs::create_dir_all(&temp.0).unwrap();
        let reserved = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let socks_port = reserved.local_addr().unwrap().port();
        drop(reserved);
        let echo = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let echo_port = echo.local_addr().unwrap().port();
        let echo_task = tokio::spawn(async move {
            if let Ok((mut socket, _)) = echo.accept().await {
                let mut buf = [0u8; 4];
                if socket.read_exact(&mut buf).await.is_ok() {
                    let _ = socket.write_all(&buf).await;
                }
            }
        });

        let ctl = temp.0.join("core.ctl");
        let config = temp.0.join("core.toml");
        let routing_config = astra_model::config::routing::routing_path_for(&config);
        let logfile = temp.0.join("core.log");
        let core_text = format!(
            "socks5_listen='127.0.0.1:{socks_port}'\nshutdown_timeout_secs=1\n[[outbounds]]\nkind='socks5'\ntag='edge'\nserver='127.0.0.1:1'\n[[outbounds]]\nkind='socks5'\ntag='later'\nserver='127.0.0.1:2'\n"
        );
        let routing_text = "default_action='block'\ngeosite_database='geosite.dat'\n[[rules]]\nkind='rule_set'\nvalue='empty'\naction='block'\n[[rules]]\nkind='geosite'\nvalue='TEST'\naction='proxy:edge'\n[[rules]]\nkind='domain_exact'\nvalue='allowed.test'\naction='direct'\n[[rules]]\nkind='domain_exact'\nvalue='blocked.test'\naction='block'\n[rule_sets.empty]\nbehavior='domain'\npayload=[]\n".to_owned();
        std::fs::write(&config, &core_text).unwrap();
        std::fs::write(&routing_config, &routing_text).unwrap();
        #[cfg(windows)]
        {
            std::fs::write(&ctl, b"").unwrap();
        }
        std::fs::write(
            temp.0.join("geosite.dat"),
            include_bytes!("data/geosite.dat"),
        )
        .unwrap();
        let log = std::fs::File::create(&logfile).unwrap();
        #[cfg(windows)]
        {
            let checked =
                astra_platform::platform::background_core(env!("CARGO_BIN_EXE_astra-core"))
                    .args(["--check".as_ref(), config.as_os_str()])
                    .env("ASTRA_CONTROL_SOCKET", &ctl)
                    .output()
                    .await
                    .unwrap();
            assert!(checked.status.success());
            assert!(
                ctl.exists(),
                "--check must leave control endpoint untouched"
            );
        }
        let mut child = astra_platform::platform::background_core(env!("CARGO_BIN_EXE_astra-core"))
            .arg(&config)
            .env("ASTRA_CONTROL_SOCKET", &ctl)
            .env("ASTRA_LOG_LEVEL", level)
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .kill_on_drop(true)
            .spawn()
            .unwrap();

        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if control::request(&ctl, astra_model::control::Command::Status)
                    .await
                    .is_ok()
                {
                    break;
                }
                assert!(
                    child.try_wait().unwrap().is_none(),
                    "{}",
                    std::fs::read_to_string(&logfile).unwrap()
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        let initial = control::explain_route(&ctl, request("suffix.test"))
            .await
            .unwrap();
        assert_eq!(initial.action, RouteAction::Proxy("edge".into()));
        assert!(initial.path.starts_with("rules[2] -> geosite(\"TEST\")"));
        assert_eq!(initial.default_action, "block");
        assert_eq!(
            initial.condition,
            Some(("domain_suffix".into(), "suffix.test".into()))
        );

        assert_eq!(
            control::explain_route(&ctl, request("allowed.test"))
                .await
                .unwrap()
                .action,
            RouteAction::Direct
        );
        assert_eq!(
            control::explain_route(&ctl, request("blocked.test"))
                .await
                .unwrap()
                .action,
            RouteAction::Block
        );
        assert_eq!(
            control::explain_route(&ctl, request("127.0.0.1"))
                .await
                .unwrap()
                .action,
            RouteAction::Direct
        );
        assert_eq!(
            control::explain_route(&ctl, request("unmatched.test"))
                .await
                .unwrap()
                .action,
            RouteAction::Block
        );

        // Exercise real SOCKS5 traffic so route/forward/closed ROUTE logs are verified end-to-end.
        let mut local = TcpStream::connect(("127.0.0.1", socks_port)).await.unwrap();
        local.write_all(&[5, 1, 0]).await.unwrap();
        let mut greeting = [0; 2];
        local.read_exact(&mut greeting).await.unwrap();
        let mut connect_local = vec![5, 1, 0, 1, 127, 0, 0, 1];
        connect_local.extend_from_slice(&echo_port.to_be_bytes());
        local.write_all(&connect_local).await.unwrap();
        let mut reply = [0; 10];
        local.read_exact(&mut reply).await.unwrap();
        assert_eq!(reply[1], 0);
        local.write_all(b"ping").await.unwrap();
        let mut pong = [0u8; 4];
        local.read_exact(&mut pong).await.unwrap();
        assert_eq!(&pong, b"ping");
        drop(local);
        let _ = echo_task.await;

        assert_eq!(socks5_connect(socks_port, "blocked.test", 443).await, 2);

        std::fs::write(
            &routing_config,
            routing_text.replace("default_action='block'", "default_action='proxy:later'"),
        )
        .unwrap();
        let before_reload = control::explain_route(&ctl, request("unmatched.test"))
            .await
            .unwrap();
        assert_eq!(before_reload.action, RouteAction::Block);
        assert_eq!(
            before_reload.default_action, "block",
            "query must use active configuration, not the edited file"
        );
        control::request(&ctl, astra_model::control::Command::Reload { path: None })
            .await
            .unwrap();
        let explanation = control::explain_route(&ctl, request("unmatched.test"))
            .await
            .unwrap();
        assert_eq!(explanation.action, RouteAction::Proxy("later".into()));
        assert!(explanation.revision > initial.revision);
        assert_eq!(explanation.path, "default_action");
        assert_eq!(explanation.default_action, "proxy:later");

        let mut invalid_port = request("invalid.test");
        invalid_port.target.port = 0;
        assert!(control::explain_route(&ctl, invalid_port).await.is_err());
        let invalid_host = request("");
        assert!(control::explain_route(&ctl, invalid_host).await.is_err());

        control::request(&ctl, astra_model::control::Command::Stop)
            .await
            .unwrap();
        assert!(tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success());
        let log = std::fs::read_to_string(&logfile).unwrap();
        if level == "info" {
            assert!(!log.contains(" ROUTE astra_route:"), "{log}");
            continue;
        }
        assert!(log.contains(" ROUTE astra_route:"), "{log}");
        for expected in [
            "phase=\"route\"",
            "phase=\"forward\"",
            "phase=\"closed\"",
            "inbound=Socks5",
            "network=Tcp",
            "action=Direct",
            "action=Block",
            "elapsed_ms=",
        ] {
            assert!(log.contains(expected), "missing {expected}: {log}");
        }
    }
}

#[test]
fn check_stdin_and_check_routing_stdin_validate_companion_routing() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let dir = Temp(std::env::temp_dir().join(format!(
        "astra-check-stdin-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )));
    std::fs::create_dir_all(&dir.0).unwrap();
    let core_path = dir.0.join("core.toml");
    let routing_path = dir.0.join("core.routing.toml");
    let core_toml = "socks5_listen = \"127.0.0.1:1080\"\n\n[[outbounds]]\nkind = \"socks5\"\ntag = \"edge\"\nserver = \"127.0.0.1:1081\"\n";
    let valid_routing = "default_action = \"proxy:edge\"\ndirect_local = true\n";
    std::fs::write(&core_path, core_toml).unwrap();
    std::fs::write(&routing_path, valid_routing).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_astra-core"))
        .args(["--check-stdin", &core_path.to_string_lossy()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(core_toml.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "check-stdin failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let mut child = Command::new(env!("CARGO_BIN_EXE_astra-core"))
        .args(["--check-routing-stdin", &core_path.to_string_lossy()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"default_action = \"proxy:missing\"\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        !out.status.success(),
        "check-routing-stdin unexpectedly accepted missing outbound tag"
    );

    let mut child = Command::new(env!("CARGO_BIN_EXE_astra-core"))
        .args(["--check-routing-stdin", &core_path.to_string_lossy()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(valid_routing.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "check-routing-stdin failed on valid routing: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn check_nodes_stdin_and_check_bundle_stdin_cli_flags() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let dir = Temp(std::env::temp_dir().join(format!(
        "astra-check-bundle-cli-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )));
    std::fs::create_dir_all(dir.0.join("nodes")).unwrap();
    let core_path = dir.0.join("core.toml");
    let ext_path = dir.0.join("nodes/shared.toml");
    let routing_path = dir.0.join("core.routing.toml");
    let core_toml = "socks5_listen = \"127.0.0.1:1080\"\nnode_files = [\"nodes/shared.toml\"]\n";
    let ext_toml = "[[outbounds]]\nkind = \"socks5\"\ntag = \"shared-node\"\nserver = \"127.0.0.1:1081\"\n";
    let routing_toml = "default_action = \"proxy:comp-node\"\n";
    std::fs::write(&core_path, core_toml).unwrap();
    std::fs::write(&ext_path, ext_toml).unwrap();
    std::fs::write(&routing_path, routing_toml).unwrap();

    let run_cli = |args: &[&str], stdin_bytes: &[u8]| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_astra-core"))
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(stdin_bytes).unwrap();
        child.wait_with_output().unwrap()
    };

    let comp_toml = "[[outbounds]]\nkind = \"socks5\"\ntag = \"comp-node\"\nserver = \"127.0.0.1:1082\"\n";
    let out = run_cli(
        &["--check-nodes-stdin", &core_path.to_string_lossy()],
        comp_toml.as_bytes(),
    );
    assert!(
        out.status.success(),
        "--check-nodes-stdin failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Duplicate against nodes/shared.toml must fail.
    let dup_toml = "[[outbounds]]\nkind = \"socks5\"\ntag = \"shared-node\"\nserver = \"127.0.0.1:1082\"\n";
    let out = run_cli(
        &["--check-nodes-stdin", &core_path.to_string_lossy()],
        dup_toml.as_bytes(),
    );
    assert!(!out.status.success());

    // --check-nodes-stdin --node-file targeting declared nodes/shared.toml.
    std::fs::write(dir.0.join("core.nodes.toml"), comp_toml).unwrap();
    let out = run_cli(
        &[
            "--check-nodes-stdin",
            &core_path.to_string_lossy(),
            "--node-file",
            &ext_path.to_string_lossy(),
        ],
        ext_toml.as_bytes(),
    );
    assert!(
        out.status.success(),
        "--check-nodes-stdin --node-file failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // --check-bundle-stdin validating full split bundle.
    let bundle_json = serde_json::json!({
        "core": "socks5_listen = \"127.0.0.1:1080\"\n",
        "routing": "default_action = \"proxy:comp-only\"\n",
        "nodes": [
            { "path": "core.nodes.toml", "text": "[[outbounds]]\nkind = \"socks5\"\ntag = \"comp-only\"\nserver = \"127.0.0.1:1099\"\n" }
        ]
    });
    let out = run_cli(
        &["--check-bundle-stdin", &core_path.to_string_lossy()],
        bundle_json.to_string().as_bytes(),
    );
    assert!(
        out.status.success(),
        "--check-bundle-stdin failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}
