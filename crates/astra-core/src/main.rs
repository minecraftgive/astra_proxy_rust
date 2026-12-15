#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> anyhow::Result<()> {
    if astra_platform::instance_settings::command(
        astra_platform::instance_settings::InstanceKind::Client,
    )? {
        return Ok(());
    }
    astra_core::entry()
}
