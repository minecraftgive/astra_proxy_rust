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
        let logfile = temp.0.join("core.log");
        let text = format!(
            "socks5_listen='127.0.0.1:{socks_port}'\nshutdown_timeout_secs=1\n[[outbounds]]\nkind='socks5'\ntag='edge'\nserver='127.0.0.1:1'\n[[outbounds]]\nkind='socks5'\ntag='later'\nserver='127.0.0.1:2'\n[routing]\ndefault_action='block'\ngeosite_database='geosite.dat'\n[[routing.rules]]\nkind='rule_set'\nvalue='empty'\naction='block'\n[[routing.rules]]\nkind='geosite'\nvalue='TEST'\naction='proxy:edge'\n[[routing.rules]]\nkind='domain_exact'\nvalue='allowed.test'\naction='direct'\n[[routing.rules]]\nkind='domain_exact'\nvalue='blocked.test'\naction='block'\n[routing.rule_sets.empty]\nbehavior='domain'\npayload=[]\n"
        );
        std::fs::write(&config, &text).unwrap();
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
            &config,
            text.replace("default_action='block'", "default_action='proxy:later'"),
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
