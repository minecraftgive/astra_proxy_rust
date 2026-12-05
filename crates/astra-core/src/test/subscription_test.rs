use super::*;
#[tokio::test]
async fn mihomo_download_follows_long_redirect_chain_and_decodes_gzip() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        for hop in 0..=5 {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
            }
            let request = String::from_utf8(request).unwrap().to_lowercase();
            assert!(request.starts_with(&format!("get /{hop}?token=private ")));
            assert!(request.contains("user-agent: mihomo/1.19.0\r\n"));
            assert!(request.contains("accept: */*\r\n"));
            assert!(request.contains("accept-encoding: gzip, deflate\r\n"));
            if hop < 5 {
                stream.write_all(format!("HTTP/1.1 302 Found\r\nLocation: /{}?token=private\r\nContent-Length: 0\r\n\r\n", hop + 1).as_bytes()).await.unwrap();
            } else {
                let data = [
                    31, 139, 8, 0, 0, 0, 0, 0, 2, 255, 203, 203, 79, 73, 45, 6, 0, 252, 5, 61, 29,
                    5, 0, 0, 0,
                ];
                stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n", data.len()).as_bytes()).await.unwrap();
                stream.write_all(&data).await.unwrap();
            }
        }
    });
    let app = App::from_texts(
            Path::new("gzip-download.toml"),
            "socks5_listen='127.0.0.1:1080'\n[[outbounds]]\nkind='socks5'\ntag='node'\nserver='127.0.0.1:9'\n".into(),
            Some("default_action='direct'\n".into()),
        )
        .unwrap();
    assert_eq!(
        download(
            &app,
            &format!("http://{address}/0?token=private"),
            &Subscription::default().user_agent,
            "DIRECT"
        )
        .await
        .unwrap(),
        "nodes"
    );
    server.await.unwrap();
}

#[tokio::test]
async fn download_uses_selected_proxy_group_and_rejects_missing_groups() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(stream.read_u8().await.unwrap());
        }
        assert!(String::from_utf8(request)
            .unwrap()
            .starts_with("CONNECT example.com:80 "));
        stream
            .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
            .await
            .unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(stream.read_u8().await.unwrap());
        }
        assert!(String::from_utf8(request).unwrap().starts_with("GET /sub "));
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nnodes")
            .await
            .unwrap();
    });
    let app = App::from_texts(Path::new("proxy-download.toml"), format!(
            "socks5_listen='127.0.0.1:1080'\n[[outbounds]]\nkind='http'\ntag='node'\nserver='{address}'\n[proxy_groups.custom]\nmembers=['node']\n"
        ), Some("default_action='direct'\n".into())).unwrap();
    assert_eq!(
        download(&app, "http://example.com/sub", "astra-test", "custom")
            .await
            .unwrap(),
        "nodes"
    );
    assert!(
        download(&app, "http://example.com/sub", "astra-test", "missing")
            .await
            .is_err()
    );
    server.await.unwrap();
}

#[tokio::test]
async fn stopped_refresh_updates_cache_and_preserves_saved_config_and_last_good_nodes() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let directory =
        std::env::temp_dir().join(format!("astra-offline-refresh-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("proxy.toml");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let valid = "proxies: [{name: imported, type: http, server: 127.0.0.1, port: 1234}]";
        for (request_path, status, body) in [
            ("/sub", 200, valid),
            ("/sub", 200, valid),
            ("/sub", 503, ""),
            ("/sub", 200, "invalid yaml: ["),
            ("/sub", 200, "proxies: []"),
            ("/sub", 200, "proxies: [{name: imported, type: invalid}, {name: new, type: http, server: 127.0.0.1, port: 4567}]"),
            ("/new", 200, "proxies: [{name: new, type: http, server: 127.0.0.1, port: 4567}]"),
        ] {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
            }
            assert!(String::from_utf8(request).unwrap().starts_with(&format!("GET {request_path} ")));
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        }
    });
    let text = format!("socks5_listen='127.0.0.1:1080'\n[subscriptions.remote]\nurl='http://{address}/sub'\nproxy='DIRECT'\n");
    let routing = Some("default_action='direct'\n".to_owned());
    std::fs::write(&path, &text).unwrap();
    assert!(refresh_once(
        &path,
        App::from_texts(&path, text.clone(), routing.clone()).unwrap()
    )
    .await
    .unwrap()
    .contains("Updated 1"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    let cached = cached_app(
        &path,
        App::from_texts(&path, text.clone(), routing.clone()).unwrap(),
    );
    assert_eq!(cached.config.proxy_groups["remote"].members, ["imported"]);
    let cache_path = super::path(&path).unwrap();
    let timestamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    std::fs::File::options()
        .write(true)
        .open(&cache_path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(timestamp))
        .unwrap();
    assert!(refresh_once(
        &path,
        App::from_texts(&path, text.clone(), routing.clone()).unwrap()
    )
    .await
    .unwrap()
    .contains("unchanged: 1"));
    let mut rebased_bytes = None;
    for _ in 0..4 {
        assert!(refresh_once(
            &path,
            App::from_texts(&path, text.clone(), routing.clone()).unwrap()
        )
        .await
        .is_err());
        let cached = cached_app(
            &path,
            App::from_texts(&path, text.clone(), routing.clone()).unwrap(),
        );
        assert_eq!(cached.config.proxy_groups["remote"].members, ["imported"]);
        let bytes = std::fs::read(&cache_path).unwrap();
        assert_eq!(
            rebased_bytes
                .get_or_insert_with(|| bytes.clone())
                .as_slice(),
            bytes.as_slice()
        );
    }
    let changed = text.replace("/sub'", "/new'");
    std::fs::write(&path, &changed).unwrap();
    let mismatch = cached_app(
        &path,
        App::from_texts(&path, changed.clone(), routing.clone()).unwrap(),
    );
    assert!(mismatch.config.proxy_groups["remote"].members.is_empty());
    assert!(refresh_once(
        &path,
        App::from_texts(&path, changed.clone(), routing.clone()).unwrap()
    )
    .await
    .unwrap()
    .contains("Updated 1"));
    let cached = cached_app(&path, App::from_texts(&path, changed, routing).unwrap());
    assert_eq!(cached.config.proxy_groups["remote"].members, ["new"]);
    server.await.unwrap();
    std::fs::remove_file(super::path(&path).unwrap()).unwrap();
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(directory).unwrap();
}
#[tokio::test]
async fn protected_download_follows_relative_redirect_and_checks_status() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        for (path, response) in [
            (
                "/first",
                "HTTP/1.1 302 Found\r\nLocation: /second\r\nContent-Length: 0\r\n\r\n",
            ),
            (
                "/second",
                "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nnodes",
            ),
            (
                "/error?token=secret",
                "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n",
            ),
        ] {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
            }
            let request = String::from_utf8(request).unwrap();
            assert!(request.starts_with(&format!("GET {path} ")));
            assert!(request.to_lowercase().contains("user-agent: astra-test"));
            stream.write_all(response.as_bytes()).await.unwrap();
        }
    });
    let app = App::from_texts(std::path::Path::new("download.toml"),
            "socks5_listen='127.0.0.1:1080'\n[[outbounds]]\nkind='socks5'\ntag='node'\nserver='127.0.0.1:1'\n".into(), Some("default_action='direct'\n".into())).unwrap();
    assert_eq!(
        download(
            &app,
            &format!("http://{address}/first"),
            "astra-test",
            "DIRECT"
        )
        .await
        .unwrap(),
        "nodes"
    );
    let error = download(
        &app,
        &format!("http://{address}/error?token=secret"),
        "astra-test",
        "DIRECT",
    )
    .await
    .unwrap_err();
    let diagnostic = astra_convert::subscription::diagnostics::error(&error);
    assert!(diagnostic.contains("HTTP 403") && !diagnostic.contains("token=secret"));
    server.await.unwrap();
}
#[test]
fn cache_survives_config_changes_and_is_ignored_after_corruption() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory =
        std::env::temp_dir().join(format!("astra-node-cache-{}-{nonce}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    let config = directory.join("proxy.toml");
    let base =
        "socks5_listen='127.0.0.1:1080'\n[subscriptions.feed]\nurl='http://127.0.0.1:1/config'\n";
    std::fs::write(&config, base).unwrap();
    let cached_outbound: OutboundConfig =
        toml::from_str("kind='socks5'\ntag='cached-node'\nserver='127.0.0.1:1234'\n").unwrap();
    let overlay = SubscriptionOverlay {
        url: "http://127.0.0.1:1/config".into(),
        outbounds: vec![cached_outbound],
        groups: BTreeMap::new(),
        managed_nodes: vec!["cached-node".into()],
        managed_groups: vec![],
    };
    let state = OverlayState::new(
        SubscriptionOverlayCache::new([("feed".into(), overlay.clone())].into_iter().collect()),
        false,
    );
    save(&config, &state).unwrap();
    save(&config, &state).unwrap();
    assert_eq!(read(&config).unwrap().cache.subscriptions["feed"], overlay);
    let routing = Some("default_action='direct'\n".to_owned());
    let original = App::from_texts(&config, base.into(), routing.clone()).unwrap();
    let app = cached_app(&config, original);
    assert!(app.outbounds.contains_key("cached-node"));
    assert_eq!(app.config.proxy_groups["feed"].members, ["cached-node"]);
    assert_eq!(app.config.proxy_groups["PROXY"].members, ["feed"]);
    assert_eq!(app.source_text, base);
    let changed =
        format!("{base}\n[[outbounds]]\nkind='socks5'\ntag='local'\nserver='127.0.0.1:1234'\n");
    let app = cached_app(
        &config,
        App::from_texts(&config, changed, routing.clone()).unwrap(),
    );
    assert_eq!(app.config.proxy_groups["feed"].members, ["cached-node"]);
    assert!(app.outbounds.contains_key("local"));
    let legacy_base = base.replace("[subscriptions.feed]", "[subscription]");
    let legacy_state = OverlayState::new(
        SubscriptionOverlayCache::new(
            [(astra_convert::subscription::LEGACY_SOURCE.into(), overlay)]
                .into_iter()
                .collect(),
        ),
        false,
    );
    save(&config, &legacy_state).unwrap();
    let app = cached_app(
        &config,
        App::from_texts(&config, legacy_base.clone(), routing.clone()).unwrap(),
    );
    assert_eq!(app.source_text, legacy_base);
    assert_eq!(
        app.config.proxy_groups["subscription"].members,
        ["cached-node"]
    );
    std::fs::write(path(&config).unwrap(), b"invalid").unwrap();
    let app = cached_app(
        &config,
        App::from_texts(&config, base.into(), routing).unwrap(),
    );
    assert!(app.outbounds.is_empty());
    std::fs::remove_file(path(&config).unwrap()).unwrap();
    std::fs::remove_file(&config).unwrap();
    std::fs::remove_dir(directory).unwrap();
}

#[tokio::test]
async fn subscription_overlay_rejects_collision_with_companion_nodes_toml_without_touching_disk() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = tempfile::tempdir().unwrap();
    let core_path = dir.path().join("core.toml");
    let nodes_path = astra_model::config::nodes::nodes_path_for(&core_path);
    let routing_path = astra_model::config::routing::routing_path_for(&core_path);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(stream.read_u8().await.unwrap());
        }
        let body = "proxies: [{name: shared-node, type: http, server: 127.0.0.1, port: 4567}]";
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });

    let core_text = format!(
        "socks5_listen='127.0.0.1:1080'\n[subscriptions.remote]\nurl='http://{address}/sub'\nproxy='DIRECT'\n"
    );
    let nodes_text = "[[outbounds]]\ntag='shared-node'\nkind='socks5'\nserver='127.0.0.1:1081'\n";
    let routing_text = "default_action='direct'\n";
    std::fs::write(&core_path, &core_text).unwrap();
    std::fs::write(&nodes_path, nodes_text).unwrap();
    std::fs::write(&routing_path, routing_text).unwrap();

    let app = App::load(&core_path).unwrap();
    assert!(app.outbounds.contains_key("shared-node"));
    let err = refresh_once(&core_path, app).await.unwrap_err();
    assert!(
        format!("{err:#}").contains("conflicts with a manual node"),
        "{err:#}"
    );
    assert_eq!(std::fs::read_to_string(&core_path).unwrap(), core_text);
    assert_eq!(std::fs::read_to_string(&nodes_path).unwrap(), nodes_text);
    assert_eq!(std::fs::read_to_string(&routing_path).unwrap(), routing_text);

    // Also verify cached overlay colliding with newly added companion node is rejected by cached_app
    let colliding_outbound: OutboundConfig =
        toml::from_str("kind='socks5'\ntag='shared-node'\nserver='127.0.0.1:9999'\n").unwrap();
    let state = OverlayState::new(
        SubscriptionOverlayCache::new(
            [(
                "remote".into(),
                SubscriptionOverlay {
                    url: format!("http://{address}/sub"),
                    outbounds: vec![colliding_outbound],
                    groups: BTreeMap::new(),
                    managed_nodes: vec!["shared-node".into()],
                    managed_groups: vec![],
                },
            )]
            .into_iter()
            .collect(),
        ),
        false,
    );
    save(&core_path, &state).unwrap();
    let app = cached_app(&core_path, App::load(&core_path).unwrap());
    // Manual companion node wins; colliding overlay is rejected
    match &app.outbounds["shared-node"] {
        OutboundConfig::Socks5 { server, .. } => assert_eq!(server, "127.0.0.1:1081"),
        other => panic!("unexpected outbound: {other:?}"),
    }
    assert!(app.config.proxy_groups["remote"].members.is_empty());
    let _ = std::fs::remove_file(path(&core_path).unwrap());
    server.await.unwrap();
}
