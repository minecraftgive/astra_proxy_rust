//! Bridge between `astra-nettool` and `astra-proxy`'s `App` outbound connector.

#[async_trait::async_trait]
impl astra_nettool::OutboundConnector for crate::App {
    fn has_target(&self, tag: &str) -> bool {
        crate::diagnostics::targets(self)
            .iter()
            .any(|item| item == tag)
    }

    fn direct_interface(&self) -> Option<String> {
        self.config
            .tun
            .as_ref()
            .and_then(|tun| tun.interface.clone())
    }

    async fn resolve_action(
        &self,
        action: &astra_model::RouteAction,
    ) -> anyhow::Result<astra_model::RouteAction> {
        self.resolve_action(action).await
    }

    async fn connect(
        &self,
        target: &astra_model::Target,
        action: &astra_model::RouteAction,
    ) -> anyhow::Result<astra_protocols::outbound::Stream> {
        self.connect(target, action).await
    }
}

pub async fn cli(args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    astra_nettool::cli(args, |path| {
        Ok(crate::subscription::cached_app(
            path,
            crate::App::load(path)?,
        ))
    })
    .await
}

#[allow(unused_imports)]
pub use astra_nettool::{run, run_detailed_context};

#[cfg(test)]
mod tests {
    use astra_nettool::OutboundConnector;

    #[tokio::test]
    async fn app_implements_outbound_connector() {
        let app = crate::App::from_text(
            std::path::Path::new("nettool-bridge.toml"),
            "standalone=true\nsocks5_listen='127.0.0.1:1080'\n[[outbounds]]\nkind='socks5'\ntag='edge'\nserver='127.0.0.1:1081'\n".into(),
        )
        .unwrap();
        let connector: &dyn OutboundConnector = &app;
        assert!(connector.has_target("DIRECT"));
        assert!(connector.has_target("edge"));
        assert!(!connector.has_target("missing-tag"));
        assert_eq!(connector.direct_interface(), None);
        assert_eq!(
            connector
                .resolve_action(&astra_model::RouteAction::Direct)
                .await
                .unwrap(),
            astra_model::RouteAction::Direct
        );
    }
}
