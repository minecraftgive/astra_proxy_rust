//! Shared rule-provider format and bounded resource loading.
pub mod geoip;
pub mod geosite;
use anyhow::{bail, ensure, Context, Result};
pub use astra_model::config::ruleset::{compile_domain_regex, parse_classical, MatchSpec, RuleSet};
use std::path::Path;
#[cfg(test)]
use std::{
    fs,
    io::{Read, Write},
    time::Duration,
};
pub trait RuleSetExt {
    fn parse(&self, data: &[u8]) -> Result<Vec<MatchSpec>>;
    fn load(&self, base: &Path) -> Result<Vec<MatchSpec>>;
    fn load_with(&self, base: &Path, loader: &ResourceLoader) -> Result<Vec<MatchSpec>>;
}
impl RuleSetExt for RuleSet {
    fn parse(&self, data: &[u8]) -> Result<Vec<MatchSpec>> {
        let text = std::str::from_utf8(data)
            .context("rule-set must be UTF-8")?
            .trim_start_matches('\u{feff}');
        match self.format.as_str() {
            "yaml" => {
                let entries = parse_yaml_payload(text)?;
                self.parse_entries(&entries)
            }
            "text" => {
                let mut output = Vec::new();
                for (line, entry) in text.lines().enumerate() {
                    let entry = entry.trim();
                    if entry.is_empty() || entry.starts_with('#') || entry.starts_with("//") {
                        continue;
                    }
                    ensure!(output.len() < 500_000, "rule-set exceeds 500000 entries");
                    let index = output.len() + 1;
                    output.push(
                        self.parse_entry(entry).with_context(|| {
                            format!("rule-set entry {index} (line {})", line + 1)
                        })?,
                    );
                }
                Ok(output)
            }
            _ => bail!("unsupported rule-set format"),
        }
    }
    fn load(&self, base: &Path) -> Result<Vec<MatchSpec>> {
        self.load_with(base, &ResourceLoader::default())
    }
    fn load_with(&self, base: &Path, loader: &ResourceLoader) -> Result<Vec<MatchSpec>> {
        self.validate()?;
        if self.path.is_none() {
            return self.parse_entries(&self.payload);
        }
        let (_, entries) = loader.load_resource_with(
            base,
            self.path.as_deref().unwrap(),
            self.url.as_deref(),
            self.interval,
            16 * 1024 * 1024,
            |data| self.parse(data),
        )?;
        Ok(entries)
    }
}

fn parse_yaml_payload(text: &str) -> Result<Vec<String>> {
    let mut docs =
        yaml_rust2::YamlLoader::load_from_str(text).context("expected YAML payload list")?;
    ensure!(docs.len() == 1, "expected YAML payload list");
    let yaml_rust2::Yaml::Hash(mut map) = docs.pop().unwrap() else {
        bail!("expected YAML payload list");
    };
    let Some(yaml_rust2::Yaml::Array(items)) =
        map.remove(&yaml_rust2::Yaml::String("payload".into()))
    else {
        bail!("expected YAML payload list");
    };
    ensure!(map.is_empty(), "expected YAML payload list");
    ensure!(items.len() <= 500_000, "rule-set exceeds 500000 entries");
    items
        .into_iter()
        .map(|item| match item {
            yaml_rust2::Yaml::String(value) => Ok(value),
            _ => bail!("expected YAML payload list"),
        })
        .collect()
}
pub use crate::routing::resource::{
    load_resource, load_resource_with, resolve, validate_redirect, validate_remote_url, LoadPolicy,
    ResourceLoader,
};

#[cfg(test)]
#[path = "../../test/routing_data_test.rs"]
mod tests;
