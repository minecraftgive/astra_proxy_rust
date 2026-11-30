use anyhow::{ensure, Context, Result};
use astra_model::{config, CoreKind};
use toml_edit::DocumentMut;

pub const DOCUMENT_LIMIT: usize = config::DOCUMENT_LIMIT;

/// A transactional draft containing the current configuration format.
pub struct Document {
    kind: CoreKind,
    text: String,
}
impl Document {
    pub fn parse(kind: CoreKind, text: &str) -> Result<Self> {
        ensure!(text.len() <= DOCUMENT_LIMIT, "configuration exceeds 1 MiB");
        let text = if kind == CoreKind::Core {
            astra_platform::config_migration::core(text)?
        } else {
            std::borrow::Cow::Borrowed(text)
        };
        let _: DocumentMut = text.parse().context("invalid TOML configuration")?;
        Ok(Self {
            kind,
            text: text.into_owned(),
        })
    }
    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn kind(&self) -> CoreKind {
        self.kind
    }
    /// Phase two after parsing: pure schema/reference validation. Certificates,
    /// downloaded rule data, listeners, and platform capabilities are prepared by cores.
    pub fn validate_structure(&self) -> Result<()> {
        config::validate_core_text(self.kind, &self.text)
    }
    pub fn parse_routing(text: &str) -> Result<astra_model::config::routing::RoutingConfig> {
        ensure!(text.len() <= DOCUMENT_LIMIT, "configuration exceeds 1 MiB");
        toml::from_str(text).context("invalid routing TOML configuration")
    }
    pub fn validate_routing_structure(text: &str) -> Result<()> {
        config::validate_routing_text(text)
    }
    pub fn template(kind: CoreKind) -> String {
        config::template(kind)
    }
    pub fn routing_template() -> String {
        config::routing_template()
    }
    pub fn routing_template_for(core_text: &str) -> String {
        config::routing_template_for(core_text)
    }
}

#[cfg(test)]
#[path = "test/document_test.rs"]
mod tests;
