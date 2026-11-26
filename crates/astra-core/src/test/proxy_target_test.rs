use super::*;
use tokio::io::AsyncWriteExt;

fn app() -> App {
    App::from_texts(
        &std::env::temp_dir().join("astra-target-test.toml"),
        "socks5_listen='127.0.0.1:1080'\n[dns]\nlisten=[]\nfake_ip=true\n".into(),
        Some("default_action='direct'\n".into()),
    )
    .unwrap()
}

#[test]
fn names_affect_rules_without_changing_real_dial_address() {
    let app = app();
    let original = Target {
        host: "203.0.113.8".into(),
        port: 443,
    };
    let (route, dial) = select(&app, &original, Some("qq.com".into())).unwrap();
    assert_eq!(route.host, "qq.com");
    assert_eq!(dial, original);
    let fake = Target {
        host: "198.18.0.8".into(),
        port: 443,
    };
    assert!(select(&app, &fake, None).is_err());
    let (route, dial) = select(&app, &fake, Some("qq.com".into())).unwrap();
    assert_eq!(route.host, "qq.com");
    assert_eq!(dial, route);
    assert!(app.restore_fake_target(&fake).is_err());
}

#[tokio::test]
async fn preface_preserves_headers_and_body_for_forwarding() {
    let payload = b"GET / HTTP/1.1\r\nHost: QQ.COM\r\nContent-Length: 4\r\n\r\nbody";
    let (mut client, mut server) = tokio::io::duplex(1024);
    client.write_all(&payload[..17]).await.unwrap();
    let writer = tokio::spawn(async move {
        tokio::task::yield_now().await;
        client.write_all(&payload[17..]).await.unwrap();
    });
    let (prefix, name) = preface(&mut server).await.unwrap();
    let mut rest = vec![];
    server.read_to_end(&mut rest).await.unwrap();
    assert_eq!([prefix, rest].concat(), payload);
    assert_eq!(name.as_deref(), Some("qq.com"));
    writer.await.unwrap();
}

#[tokio::test]
async fn server_first_protocol_wait_is_bounded_and_partial_bytes_are_retained() {
    let (mut client, mut server) = tokio::io::duplex(1024);
    client.write_all(b"GET ").await.unwrap();
    let (prefix, name) =
        tokio::time::timeout(std::time::Duration::from_secs(1), preface(&mut server))
            .await
            .unwrap()
            .unwrap();
    assert_eq!(prefix, b"GET ");
    assert_eq!(name, None);
}
