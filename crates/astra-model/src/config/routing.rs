use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingConfig {
    pub default_action: String,
    #[serde(default = "enabled")]
    pub direct_local: bool,
    #[serde(default)]
    pub rules: Vec<RuleSpec>,
    #[serde(default)]
    pub rule_sets: BTreeMap<String, super::ruleset::RuleSet>,
    #[serde(default)]
    pub geoip_database: Option<String>,
    #[serde(default)]
    pub geoip_url: Option<String>,
    #[serde(default = "geoip_interval")]
    pub geoip_interval: u64,
    #[serde(default)]
    pub geosite_database: Option<String>,
    #[serde(default)]
    pub geosite_url: Option<String>,
    #[serde(default = "geoip_interval")]
    pub geosite_interval: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleSpec {
    pub kind: String,
    pub value: String,
    pub action: String,
}

fn geoip_interval() -> u64 {
    86400
}

fn enabled() -> bool {
    true
}

pub fn routing_path_for(config_path: &std::path::Path) -> std::path::PathBuf {
    if config_path.extension().and_then(|e| e.to_str()) == Some("toml") {
        if let Some(stem) = config_path.file_stem() {
            let mut name = stem.to_os_string();
            name.push(".routing.toml");
            return config_path.with_file_name(name);
        }
    }
    let mut name = config_path
        .file_name()
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_default();
    if name.is_empty() {
        let mut full = config_path.as_os_str().to_os_string();
        full.push(".routing.toml");
        return std::path::PathBuf::from(full);
    }
    name.push(".routing.toml");
    config_path.with_file_name(name)
}

pub fn parse_action(input: &str) -> anyhow::Result<crate::RouteAction> {
    match input {
        "direct" => Ok(crate::RouteAction::Direct),
        "block" => Ok(crate::RouteAction::Block),
        s if s.starts_with("proxy:") && s.len() > 6 && s.len() <= 70 => {
            Ok(crate::RouteAction::Proxy(s[6..].to_owned()))
        }
        _ => anyhow::bail!("invalid action: {input} (expected direct, block, proxy:TAG)"),
    }
}

fn validate_action_target(
    action: &str,
    outbounds: &[super::protocol::OutboundConfig],
    groups: &BTreeMap<String, crate::groups::Group>,
) -> anyhow::Result<()> {
    if let crate::RouteAction::Proxy(tag) = parse_action(action)? {
        anyhow::ensure!(
            !crate::groups::builtin(&tag)
                && (outbounds.iter().any(|ob| ob.tag() == tag)
                    || groups.contains_key(&tag)
                    || (tag == "PROXY" && (!outbounds.is_empty() || !groups.is_empty()))),
            "routing action references unknown outbound or proxy group: {tag}"
        );
    }
    Ok(())
}

impl RoutingConfig {
    pub fn validate_structure(&self) -> anyhow::Result<()> {
        use anyhow::Context;
        use std::collections::HashSet;
        parse_action(&self.default_action)?;
        // Validate definitions without downloading unused or disabled resources.
        let referenced: HashSet<&str> = self
            .rules
            .iter()
            .filter(|r| r.kind == "rule_set")
            .map(|r| r.value.as_str())
            .collect();
        for (name, source) in &self.rule_sets {
            anyhow::ensure!(
                !name.trim().is_empty() && name.len() <= 128 && !name.chars().any(char::is_control),
                "invalid rule-set name: {name:?}"
            );
            source
                .validate()
                .with_context(|| format!("rule_sets[{name:?}]"))?;
            if source.enabled && source.path.is_none() && !referenced.contains(name.as_str()) {
                source
                    .parse_entries(&source.payload)
                    .with_context(|| format!("rule_sets[{name:?}]"))?;
            }
        }
        for (index, spec) in self.rules.iter().enumerate() {
            parse_action(&spec.action).with_context(|| format!("rules[{}] action", index + 1))?;
            spec.validate_match()
                .with_context(|| format!("rules[{}]", index + 1))?;
            if spec.kind == "rule_set" {
                anyhow::ensure!(
                    self.rule_sets.contains_key(&spec.value),
                    "unknown rule-set: {}",
                    spec.value
                );
            }
        }
        Ok(())
    }

    pub fn validate_actions(
        &self,
        outbounds: &[super::protocol::OutboundConfig],
        groups: &BTreeMap<String, crate::groups::Group>,
    ) -> anyhow::Result<()> {
        use anyhow::Context;
        validate_action_target(&self.default_action, outbounds, groups)
            .context("routing.default_action")?;
        for (index, spec) in self.rules.iter().enumerate() {
            validate_action_target(&spec.action, outbounds, groups)
                .with_context(|| format!("routing.rules[{}].action", index + 1))?;
        }
        Ok(())
    }
}

impl RuleSpec {
    /// Validate a matcher without opening its referenced resource.
    pub fn validate_match(&self) -> anyhow::Result<()> {
        Self::validate_value(&self.kind, &self.value)
    }

    pub fn validate_value(kind: &str, input: &str) -> anyhow::Result<()> {
        use anyhow::{ensure, Context};
        match kind {
            "domain_exact" | "domain_suffix" | "domain_subdomain" => {
                ensure!(!input.contains('*'), "use domain_pattern for wildcards");
                normalize_domain(input)?;
            }
            "domain_pattern" => {
                let key = normalize_domain(input)?;
                ensure!(
                    key.split('.')
                        .all(|part| !part.is_empty() && (!part.contains('*') || part == "*")),
                    "invalid domain pattern"
                );
            }
            "domain_keyword" => ensure!(
                !input.is_empty() && input.len() <= 253 && !input.chars().any(char::is_whitespace),
                "invalid domain keyword"
            ),
            "domain_regex" => {
                super::ruleset::compile_domain_regex(input)?;
            }
            "geoip" => {
                super::ruleset::geoip_category(input)?;
            }
            "geosite" => {
                super::ruleset::geosite_selector(input)?;
            }
            "ip_cidr" => {
                input.parse::<ipnet::IpNet>().context("invalid CIDR")?;
            }
            "port" => ensure!(
                input.parse::<u16>().is_ok_and(|p| p > 0),
                "invalid destination port"
            ),
            "network" => ensure!(matches!(input, "tcp" | "udp"), "invalid network"),
            "process_name" | "process_path" => {
                ensure!(
                    !input.trim().is_empty() && input.len() <= 4096 && !input.contains('\0'),
                    "invalid process rule"
                );
                if kind == "process_name" {
                    ensure!(
                        !input.contains(['/', '\\']),
                        "process_name expects a file name"
                    );
                } else {
                    ensure!(
                        input.starts_with('/')
                            || input.starts_with("\\\\")
                            || (input.as_bytes().get(1) == Some(&b':')
                                && matches!(input.as_bytes().get(2), Some(b'/' | b'\\'))),
                        "process_path expects an absolute executable path"
                    );
                }
            }
            "rule_set" => ensure!(!input.trim().is_empty(), "empty rule-set reference"),
            other => anyhow::bail!("unsupported rule kind: {other}"),
        }
        Ok(())
    }
}

pub fn normalize_domain(s: &str) -> anyhow::Result<String> {
    let d = s.trim_end_matches('.').to_ascii_lowercase();
    if d.is_empty()
        || d.len() > 253
        || d.chars().any(char::is_whitespace)
        || d.contains([',', '/', '\\', '+', '\0'])
        || d.split('.').any(str::is_empty)
    {
        anyhow::bail!("invalid domain rule: {s}");
    }
    Ok(d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn routing_path_for_replaces_toml_extension_or_appends_suffix() {
        assert_eq!(
            routing_path_for(Path::new("/dir/core.toml")),
            Path::new("/dir/core.routing.toml")
        );
        assert_eq!(
            routing_path_for(Path::new("core.toml")),
            Path::new("core.routing.toml")
        );
        assert_eq!(
            routing_path_for(Path::new("/dir/example.core.toml")),
            Path::new("/dir/example.core.routing.toml")
        );
        assert_eq!(
            routing_path_for(Path::new("/dir/core")),
            Path::new("/dir/core.routing.toml")
        );
    }

    #[test]
    fn validate_action_target_allows_default_proxy_only_when_targets_exist() {
        let outbound: super::super::protocol::OutboundConfig = serde_json::from_value(
            serde_json::json!({"tag": "edge", "kind": "socks5", "server": "127.0.0.1:1081"}),
        )
        .unwrap();
        let mut groups = BTreeMap::new();
        assert!(validate_action_target("proxy:PROXY", &[], &groups).is_err());
        validate_action_target("proxy:PROXY", std::slice::from_ref(&outbound), &groups).unwrap();
        groups.insert(
            "custom".into(),
            crate::groups::Group {
                members: vec!["DIRECT".into()],
                ..Default::default()
            },
        );
        validate_action_target("proxy:PROXY", &[], &groups).unwrap();
        validate_action_target("proxy:edge", &[outbound], &groups).unwrap();
        validate_action_target("proxy:custom", &[], &groups).unwrap();
        assert!(validate_action_target("proxy:DIRECT", &[], &groups).is_err());
        assert!(validate_action_target("proxy:REJECT", &[], &groups).is_err());
    }
}
