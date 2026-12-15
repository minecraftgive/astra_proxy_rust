#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if astra_platform::instance_settings::command(
        astra_platform::instance_settings::InstanceKind::Server,
    )? {
        return Ok(());
    }
    astra_server_core::run().await
}
