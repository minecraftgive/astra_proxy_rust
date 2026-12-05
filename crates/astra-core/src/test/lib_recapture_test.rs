use super::*;
#[cfg(windows)]
use crate::inbound::{Flow, FlowPolicy};
#[cfg(windows)]
use astra_model::{Inbound, Network};
use astra_model::{RouteAction, Target};

impl App {
    async fn connect_resolved(
        &self,
        target: &Target,
        action: &RouteAction,
    ) -> Result<outbound::Stream> {
        self.connect_resolved_on(target, action, None).await
    }
}

#[tokio::test]
async fn tun_direct_keeps_loopback_and_rejects_unscoped_link_local() {
    let app = App::from_texts(
        std::path::Path::new("tun-direct.toml"),
        "socks5_listen='127.0.0.1:1080'\n[tun]\nname='test-only'\n".into(),
        Some("default_action='direct'\n".into()),
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = Target {
        host: "127.0.0.1".into(),
        port: listener.local_addr().unwrap().port(),
    };
    let _client = app
        .connect_resolved(&target, &RouteAction::Direct)
        .await
        .unwrap();
    let _server = listener.accept().await.unwrap();
    let link_local = Target {
        host: "fe80::123".into(),
        port: 53,
    };
    let result = app
        .connect_resolved(&link_local, &RouteAction::Direct)
        .await;
    match result {
        Err(error) => assert!(error.to_string().contains("egress.interface"), "{error:#}"),
        Ok(_) => panic!("unscoped link-local must be rejected before dialing"),
    }
}

#[cfg(windows)]
#[tokio::test]
async fn tun_rejects_recaptured_proxy_connections() {
    let app = App::from_texts(
            std::path::Path::new("recapture.toml"),
            "socks5_listen='127.0.0.1:1080'\n[[outbounds]]\nkind='socks5'\ntag='edge'\nserver='127.0.0.1:1081'\n".into(),
            Some("default_action='proxy:edge'\n".into()),
        ).unwrap();
    let target = Target {
        host: "fe80::123".into(),
        port: 53,
    };
    // Exercise OS ownership lookup too: TUN must not skip it.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let destination = listener.local_addr().unwrap();
    let client = tokio::net::TcpStream::connect(destination).await.unwrap();
    let (_server, _) = listener.accept().await.unwrap();
    let result = Flow::new(
        &target,
        Inbound::Tun,
        Network::Tcp,
        Some(client.local_addr().unwrap()),
        Some(destination),
    )
    .plan(&app, FlowPolicy::Requested)
    .await;
    assert!(result.err().unwrap().to_string().contains("recaptured"));
}
