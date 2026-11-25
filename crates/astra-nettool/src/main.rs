struct UnsupportedOutbound;

#[async_trait::async_trait]
impl astra_nettool::OutboundConnector for UnsupportedOutbound {
    fn has_target(&self, _tag: &str) -> bool {
        false
    }

    fn direct_interface(&self) -> Option<String> {
        None
    }

    async fn resolve_action(
        &self,
        action: &astra_model::RouteAction,
    ) -> anyhow::Result<astra_model::RouteAction> {
        Ok(action.clone())
    }

    async fn connect(
        &self,
        _target: &astra_model::Target,
        _action: &astra_model::RouteAction,
    ) -> anyhow::Result<astra_protocols::outbound::Stream> {
        anyhow::bail!("--via outbound requires running via `astra-proxy --nettool`")
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    astra_nettool::cli(
        std::env::args().skip(1),
        |_| -> anyhow::Result<UnsupportedOutbound> {
            anyhow::bail!("--via outbound requires running via `astra-proxy --nettool`")
        },
    )
    .await
}
