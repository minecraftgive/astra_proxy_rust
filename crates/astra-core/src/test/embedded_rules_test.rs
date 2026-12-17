use super::*;
use crate::{config::ProxyConfigExt, inbound::Flow, inbound::FlowPolicy, App};
use astra_model::{config::proxy::ProxyConfig, Inbound, Network, RouteAction, Target};
use std::path::PathBuf;

struct TempDir(PathBuf);
impl TempDir {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn proxy_config_validation_requires_routing_unless_self_routed() {
    use astra_model::config::routing::RoutingConfig;

    let valid: ProxyConfig = toml::from_str("socks5_listen = '127.0.0.1:1080'\n").unwrap();
    let routing: RoutingConfig = toml::from_str("default_action = 'direct'\nrules = []\n").unwrap();
    assert!(valid.validate_with_routing(Some(&routing)).is_ok());

    assert!(valid.validate().is_err());
    assert!(toml::from_str::<ProxyConfig>(
        "socks5_listen = '127.0.0.1:1080'\n[routing]\ndefault_action = 'direct'\n"
    )
    .is_err());

    let unknown_target: RoutingConfig =
        toml::from_str("default_action = 'proxy:missing'\n").unwrap();
    assert!(valid.validate_with_routing(Some(&unknown_target)).is_err());

    let blank_ruleset: RoutingConfig =
        toml::from_str("default_action = 'direct'\n[rule_sets.bad]\npath = '   '\n").unwrap();
    assert!(valid.validate_with_routing(Some(&blank_ruleset)).is_err());
}

#[tokio::test]
async fn embedded_routing_routes_and_explains_without_ipc() {
    let dir = TempDir::new("astra-embedded-rules");
    let rules_path = dir.path().join("domains.yaml");
    std::fs::write(&rules_path, "payload: ['DOMAIN,example.com']\n").unwrap();

    let core_path = dir.path().join("core.toml");
    let routing_path = dir.path().join("core.routing.toml");
    let core_text = "socks5_listen = '127.0.0.1:1080'\ndecision_cache_ttl_secs = 60\n[[outbounds]]\nkind = 'socks5'\ntag = 'edge'\nserver = '127.0.0.1:1081'\n[proxy_groups.PROXY]\nmembers = ['edge']\n".to_owned();
    let routing_text = "default_action = 'direct'\ndirect_local = false\n[[rules]]\nkind = 'rule_set'\nvalue = 'domains'\naction = 'proxy:PROXY'\n[rule_sets.domains]\nbehavior = 'classical'\npath = 'domains.yaml'\n".to_owned();
    std::fs::write(&core_path, &core_text).unwrap();
    std::fs::write(&routing_path, &routing_text).unwrap();

    let app = App::load(&core_path).unwrap();
    assert!(app.rules.embedded.is_some());
    assert!(app.rules.resource_watch.is_some());

    let example = Target {
        host: "example.com".into(),
        port: 443,
    };
    let decision = Flow::new(&example, Inbound::Socks5, Network::Tcp, None, None)
        .plan(&app, FlowPolicy::Requested)
        .await
        .unwrap();
    assert_eq!(decision.action, RouteAction::Proxy("edge".into()));

    let explanation = app
        .rules
        .explain_route(RouteRequest {
            target: example,
            destination_ip: None,
            network: Network::Tcp,
            inbound: Inbound::Socks5,
            process: None,
        })
        .unwrap();
    assert_eq!(explanation.revision, 1);
    assert_eq!(explanation.action, RouteAction::Proxy("PROXY".into()));
    assert_eq!(
        explanation.condition,
        Some(("domain_exact".into(), "example.com".into()))
    );
}

#[tokio::test]
async fn config_reload_increments_revision_and_invalidates_decision_cache() {
    let dir = TempDir::new("astra-reload-cache");
    let core_path = dir.path().join("core.toml");
    let core_text = "socks5_listen = '127.0.0.1:1080'\ndecision_cache_ttl_secs = 60\n[[outbounds]]\nkind = 'socks5'\ntag = 'edge'\nserver = '127.0.0.1:1081'\n[proxy_groups.PROXY]\nmembers = ['edge']\n".to_owned();
    let routing_base = "default_action = 'direct'\ndirect_local = false\n[[rules]]\nkind = 'domain_exact'\nvalue = 'example.com'\n";
    let old = App::from_texts(
        &core_path,
        core_text.clone(),
        Some(format!("{routing_base}action = 'proxy:PROXY'\n")),
    )
    .unwrap();
    let example = Target {
        host: "example.com".into(),
        port: 443,
    };

    assert_eq!(
        old.route(&example, Inbound::Socks5).await.unwrap(),
        RouteAction::Proxy("PROXY".into())
    );
    let cached = old.cache.as_ref().expect("decision cache enabled");
    cached.run_pending_tasks();
    assert_eq!(cached.entry_count(), 1);
    assert_eq!(
        cached
            .get(&CacheKeyRef {
                destination_ip: None,
                target: &example,
                revision: 1,
                network: Network::Tcp,
                inbound: Inbound::Socks5,
                process: None,
            })
            .map(|entry| entry.action.clone()),
        Some(RouteAction::Proxy("PROXY".into()))
    );

    let candidate = App::from_texts(
        &core_path,
        core_text,
        Some(format!("{routing_base}action = 'block'\n")),
    )
    .unwrap();
    candidate.rules.inherit_revision(&old.rules);
    assert_eq!(old.rules.revision(), Some(1));
    assert_eq!(candidate.rules.revision(), Some(2));
    assert!(candidate.rules.revision() > old.rules.revision());

    // Even when queried against the previous generation's cache instance,
    // advancing revision prevents returning the cached revision=1 decision.
    let updated = candidate
        .rules
        .decide(
            Mode::Rule,
            Some(cached),
            Query {
                target: &example,
                inbound: Inbound::Socks5,
                network: Network::Tcp,
                process: None,
                destination_ip: None,
            },
        )
        .unwrap();
    assert_eq!(updated, RouteAction::Block);
}

#[tokio::test]
async fn resource_watch_and_reload_resources_detect_local_updates_without_recreating_app() {
    let dir = TempDir::new("astra-resource-watch");
    let rules_path = dir.path().join("domains.yaml");
    std::fs::write(&rules_path, "payload: ['DOMAIN,dynamic.test']\n").unwrap();

    let core_path = dir.path().join("core.toml");
    let core_text = "watch_config = true\nsocks5_listen = '127.0.0.1:1080'\ndecision_cache_ttl_secs = 60\n[[outbounds]]\nkind = 'socks5'\ntag = 'edge'\nserver = '127.0.0.1:1081'\n[proxy_groups.PROXY]\nmembers = ['edge']\n".to_owned();
    let routing_text = "default_action = 'direct'\ndirect_local = false\n[[rules]]\nkind = 'rule_set'\nvalue = 'domains'\naction = 'proxy:PROXY'\n[rule_sets.domains]\nbehavior = 'classical'\npath = 'domains.yaml'\n".to_owned();
    let app = App::from_texts(&core_path, core_text, Some(routing_text)).unwrap();

    let dynamic = Target {
        host: "dynamic.test".into(),
        port: 443,
    };
    let other = Target {
        host: "other.test".into(),
        port: 443,
    };
    assert_eq!(
        app.route(&dynamic, Inbound::Socks5).await.unwrap(),
        RouteAction::Proxy("PROXY".into())
    );
    assert_eq!(
        app.route(&other, Inbound::Socks5).await.unwrap(),
        RouteAction::Direct
    );

    let watch = app.rules.resource_watch.as_ref().unwrap();
    assert!(!watch.lock().await.due(app.config.watch_config));

    // Modify the local resource with a distinct byte length so metadata change is unambiguous.
    std::fs::write(
        &rules_path,
        "payload: ['DOMAIN,other.test', 'DOMAIN,second.test']\n",
    )
    .unwrap();
    {
        let mut guard = watch.lock().await;
        assert!(guard.due(app.config.watch_config));
        guard.attempted();
        assert!(!guard.due(app.config.watch_config));
    }

    let routing = app.routing_config.as_ref().unwrap();
    let revision = app.rules.reload_resources(dir.path(), routing).unwrap();
    assert_eq!(revision, 2);

    assert_eq!(
        app.route(&dynamic, Inbound::Socks5).await.unwrap(),
        RouteAction::Direct
    );
    assert_eq!(
        app.route(&other, Inbound::Socks5).await.unwrap(),
        RouteAction::Proxy("PROXY".into())
    );
    assert_eq!(
        Flow::new(&other, Inbound::Socks5, Network::Tcp, None, None)
            .plan(&app, FlowPolicy::Requested)
            .await
            .unwrap()
            .action,
        RouteAction::Proxy("edge".into())
    );
    let explanation = app
        .rules
        .explain_route(RouteRequest {
            target: other,
            destination_ip: None,
            network: Network::Tcp,
            inbound: Inbound::Socks5,
            process: None,
        })
        .unwrap();
    assert_eq!(explanation.revision, 2);
    assert_eq!(explanation.action, RouteAction::Proxy("PROXY".into()));
}

#[tokio::test]
async fn resource_watch_refreshes_stale_remote_cache_and_updates_decisions() {
    use std::io::{Read, Write};
    let dir = TempDir::new("astra-resource-stale");
    let source = dir.path().join("remote.yaml");
    std::fs::write(&source, "payload: ['DOMAIN,stale.test']\n").unwrap();
    let runtime_cache = astra_platform::storage::runtime_path(&source, "resources").unwrap();
    let _ = std::fs::remove_file(&runtime_cache);

    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/remote.yaml", server.local_addr().unwrap());
    let worker = std::thread::spawn(move || {
        let (mut stream, _) = server.accept().unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let mut request = [0; 1024];
        let _ = stream.read(&mut request).unwrap();
        let body = "payload: ['DOMAIN,refreshed.test', 'DOMAIN,extra.test']\n";
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).unwrap();
    });

    let core_path = dir.path().join("core.toml");
    let core_text = "socks5_listen = '127.0.0.1:1080'\ndecision_cache_ttl_secs = 60\n[[outbounds]]\nkind = 'socks5'\ntag = 'edge'\nserver = '127.0.0.1:1081'\n[proxy_groups.PROXY]\nmembers = ['edge']\n".to_owned();
    let routing_text = format!(
        "default_action = 'direct'\ndirect_local = false\n[[rules]]\nkind = 'rule_set'\nvalue = 'remote'\naction = 'proxy:PROXY'\n[rule_sets.remote]\nbehavior = 'classical'\npath = 'remote.yaml'\nurl = '{url}'\ninterval = 3600\n"
    );
    let app = App::from_texts(&core_path, core_text, Some(routing_text)).unwrap();
    let watch = app.rules.resource_watch.as_ref().unwrap();
    // Startup served the uncached/stale local seed immediately, so immediate refresh is due even with watch_config = false.
    assert!(watch.lock().await.due(false));
    assert_eq!(
        app.route(
            &Target {
                host: "stale.test".into(),
                port: 443,
            },
            Inbound::Socks5,
        )
        .await
        .unwrap(),
        RouteAction::Proxy("PROXY".into())
    );

    watch.lock().await.attempted();
    let revision = app
        .rules
        .reload_resources(dir.path(), app.routing_config.as_ref().unwrap())
        .unwrap();
    worker.join().unwrap();
    assert_eq!(revision, 2);
    assert_eq!(
        app.route(
            &Target {
                host: "stale.test".into(),
                port: 443,
            },
            Inbound::Socks5,
        )
        .await
        .unwrap(),
        RouteAction::Direct
    );
    assert_eq!(
        app.route(
            &Target {
                host: "refreshed.test".into(),
                port: 443,
            },
            Inbound::Socks5,
        )
        .await
        .unwrap(),
        RouteAction::Proxy("PROXY".into())
    );
    let _ = std::fs::remove_file(&runtime_cache);
}

#[tokio::test]
async fn routing_context_uses_original_destination_only_for_transparent_inbounds() {
    let dir = TempDir::new("astra-route-context");
    let app = App::from_texts(
        &dir.path().join("core.toml"),
        "socks5_listen='127.0.0.1:1080'\n".into(),
        Some("default_action='direct'\n[[rules]]\nkind='ip_cidr'\nvalue='203.0.113.0/24'\naction='block'\n".into()),
    )
    .unwrap();
    let cases = [
        (
            Inbound::Socks5,
            "qq.com",
            "203.0.113.8:443",
            RouteAction::Direct,
        ),
        (
            Inbound::HttpConnect,
            "qq.com",
            "203.0.113.8:443",
            RouteAction::Direct,
        ),
        (
            Inbound::Tun,
            "qq.com",
            "203.0.113.8:443",
            RouteAction::Block,
        ),
        (
            Inbound::Socks5,
            "203.0.113.8",
            "127.0.0.1:1080",
            RouteAction::Block,
        ),
    ];
    for (inbound, host, destination, expected) in cases {
        assert_eq!(
            Flow::new(
                &Target {
                    host: host.into(),
                    port: 443,
                },
                inbound,
                Network::Tcp,
                None,
                Some(destination.parse().unwrap()),
            )
            .plan(&app, FlowPolicy::Requested)
            .await
            .unwrap()
            .action,
            expected
        );
    }
}

#[tokio::test]
async fn fake_ip_restores_domain_for_tcp_and_udp_routing() {
    let dir = TempDir::new("astra-dns-rule");
    let core_text = "socks5_listen='127.0.0.1:1080'\n[dns]\nlisten=[]\nfake_ip=true\n";
    let routing_text = "default_action='direct'\n[[rules]]\nkind='domain_exact'\nvalue='blocked.example'\naction='block'\n";
    let app = App::from_texts(
        &dir.path().join("core.toml"),
        core_text.into(),
        Some(routing_text.into()),
    )
    .unwrap();
    let query = astra_dns::wire::query("blocked.example", hickory_proto::rr::RecordType::A)
        .unwrap()
        .to_vec()
        .unwrap();
    let reply =
        hickory_proto::op::Message::from_vec(&app.dns_answer(&query).await.unwrap()).unwrap();
    let hickory_proto::rr::RData::A(ip) = reply.answers[0].data else {
        panic!()
    };
    let target = app
        .restore_target(&Target {
            host: ip.0.to_string(),
            port: 443,
        })
        .unwrap();
    for network in [Network::Tcp, Network::Udp] {
        assert_eq!(
            app.route_network(&target, Inbound::Tun, network)
                .await
                .unwrap(),
            RouteAction::Block
        );
    }
}

#[tokio::test]
async fn explain_route_populates_one_based_rule_number_and_rejects_fake_ip() {
    let dir = TempDir::new("astra-explain-rule-number");
    let core_path = dir.path().join("core.toml");
    let core_text = "socks5_listen='127.0.0.1:1080'\n[[outbounds]]\nkind='socks5'\ntag='edge'\nserver='127.0.0.1:1081'\n[proxy_groups.PROXY]\nmembers=['edge']\n".to_owned();
    let routing_text = "default_action='direct'\ndirect_local=false\n[[rules]]\nkind='domain_exact'\nvalue='first.example'\naction='proxy:PROXY'\n[[rules]]\nkind='domain_suffix'\nvalue='second.example'\naction='block'\n".to_owned();
    let app = App::from_texts(&core_path, core_text, Some(routing_text)).unwrap();

    let first = app
        .rules
        .explain_route(RouteRequest {
            destination_ip: None,
            target: Target {
                host: "first.example".into(),
                port: 443,
            },
            network: Network::Tcp,
            inbound: Inbound::Socks5,
            process: None,
        })
        .unwrap();
    assert_eq!(first.rule_number, Some(1));
    assert_eq!(first.action, RouteAction::Proxy("PROXY".into()));

    let second = app
        .rules
        .explain_route(RouteRequest {
            destination_ip: Some("1.1.1.1".parse().unwrap()),
            target: Target {
                host: "sub.second.example".into(),
                port: 443,
            },
            network: Network::Tcp,
            inbound: Inbound::Socks5,
            process: None,
        })
        .unwrap();
    assert_eq!(second.rule_number, Some(2));
    assert_eq!(second.action, RouteAction::Block);

    let fallback = app
        .rules
        .explain_route(RouteRequest {
            destination_ip: None,
            target: Target {
                host: "unmatched.example".into(),
                port: 443,
            },
            network: Network::Tcp,
            inbound: Inbound::Socks5,
            process: None,
        })
        .unwrap();
    assert_eq!(fallback.rule_number, None);
    assert_eq!(fallback.action, RouteAction::Direct);

    for fake_ip in ["198.18.0.45", "198.19.255.1"] {
        let err = app
            .rules
            .explain_route(RouteRequest {
                destination_ip: Some(fake_ip.parse().unwrap()),
                target: Target {
                    host: "example.com".into(),
                    port: 443,
                },
                network: Network::Tcp,
                inbound: Inbound::Tun,
                process: None,
            })
            .unwrap_err();
        assert!(
            err.contains("Fake-IP") || err.contains("198.18.0.0/15"),
            "{err}"
        );
    }
}
