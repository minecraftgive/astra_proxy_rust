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
fn proxy_config_validation_accepts_rule_file_without_rule_socket_and_rejects_blank() {
    let valid: ProxyConfig = toml::from_str(
        "rule_file = 'rule.toml'\nsocks5_listen = '127.0.0.1:1080'\n",
    )
    .unwrap();
    assert!(valid.validate().is_ok());

    let blank: ProxyConfig = toml::from_str(
        "rule_file = '   '\nsocks5_listen = '127.0.0.1:1080'\n",
    )
    .unwrap();
    assert!(blank.validate().is_err());

    let neither: ProxyConfig = toml::from_str("socks5_listen = '127.0.0.1:1080'\n").unwrap();
    assert!(neither.validate().is_err());
}

#[tokio::test]
async fn embedded_rule_file_routes_reloads_and_explains_without_rule_core_ipc() {
    let dir = TempDir::new("astra-embedded-rules");
    let rule_path = dir.path().join("rules.toml");
    std::fs::write(
        &rule_path,
        "default_action = 'direct'\ndirect_local = false\n[[rules]]\nkind = 'domain_exact'\nvalue = 'example.com'\naction = 'proxy:PROXY'\n",
    )
    .unwrap();

    let proxy_path = dir.path().join("proxy.toml");
    let proxy_text = "rule_file = 'rules.toml'\nsocks5_listen = '127.0.0.1:1080'\ndecision_cache_ttl_secs = 60\n[[outbounds]]\nkind = 'socks5'\ntag = 'edge'\nserver = '127.0.0.1:1081'\n[proxy_groups.PROXY]\nmembers = ['edge']\n".to_owned();

    let app = App::from_text(&proxy_path, proxy_text).unwrap();
    assert!(app.rules.rule_client.is_none());
    assert!(app.rules.embedded.is_some());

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
            api_version: API_VERSION,
            id: 1,
            target: example.clone(),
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

    std::fs::write(
        &rule_path,
        "default_action = 'direct'\ndirect_local = false\n[[rules]]\nkind = 'domain_exact'\nvalue = 'example.com'\naction = 'block'\n",
    )
    .unwrap();
    app.rules.reload_embedded().unwrap();

    let updated = Flow::new(&example, Inbound::Socks5, Network::Tcp, None, None)
        .plan(&app, FlowPolicy::Requested)
        .await
        .unwrap();
    assert_eq!(updated.action, RouteAction::Block);

    let updated_explanation = app
        .rules
        .explain_route(RouteRequest {
            api_version: API_VERSION,
            id: 2,
            target: example,
            destination_ip: None,
            network: Network::Tcp,
            inbound: Inbound::Socks5,
            process: None,
        })
        .unwrap();
    assert_eq!(updated_explanation.revision, 2);
    assert_eq!(updated_explanation.action, RouteAction::Block);
}
