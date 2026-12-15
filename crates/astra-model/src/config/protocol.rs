use serde::{Deserialize, Serialize};
use std::collections::HashMap;
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    Tuic,
    Vless,
    Vmess,
    Shadowsocks,
    Hysteria2,
    Trojan,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct NodeConfig {
    pub protocol: Protocol,
    pub server: String,
    pub port: u16,
    pub uuid: Option<String>,
    pub password: Option<String>,
    pub cipher: Option<String>,
    pub encryption: Option<String>,
    pub flow: Option<String>,
    pub tls: Option<TlsOptions>,
    #[serde(default)]
    pub transport: TransportOptions,
    pub mux: Option<String>,
    pub obfs_password: Option<String>,
    pub pin_sha256: Option<String>,
    pub tuic_udp_mode: Option<String>,
    pub tuic_idle_timeout_secs: Option<u64>,
    pub congestion_control: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TlsOptions {
    pub server_name: String,
    pub ca_file: Option<String>,
    pub fingerprint: Option<String>,
    pub cert_pin_sha256: Option<String>,
    pub reality_public_key: Option<String>,
    pub reality_short_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct TransportOptions {
    pub kind: TransportKind,
    pub path: Option<String>,
    pub host: Option<String>,
    pub service_name: Option<String>,
    pub mode: Option<String>,
    pub headers: HashMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TransportKind {
    #[default]
    Tcp,
    Ws,
    Grpc,
    HttpUpgrade,
    Xhttp,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum OutboundConfig {
    Native {
        tag: String,
        #[serde(
            default,
            alias = "dialer-proxy",
            skip_serializing_if = "Option::is_none"
        )]
        dialer_proxy: Option<String>,
        config: Box<NodeConfig>,
    },
    Socks5 {
        tag: String,
        #[serde(
            default,
            alias = "dialer-proxy",
            skip_serializing_if = "Option::is_none"
        )]
        dialer_proxy: Option<String>,
        server: String,
        #[serde(default)]
        username: Option<String>,
        #[serde(default)]
        password: Option<String>,
    },
    Http {
        tag: String,
        #[serde(
            default,
            alias = "dialer-proxy",
            skip_serializing_if = "Option::is_none"
        )]
        dialer_proxy: Option<String>,
        server: String,
        #[serde(default)]
        username: Option<String>,
        #[serde(default)]
        password: Option<String>,
    },
}
impl OutboundConfig {
    pub fn tag(&self) -> &str {
        match self {
            Self::Native { tag, .. } | Self::Http { tag, .. } | Self::Socks5 { tag, .. } => tag,
        }
    }
}

impl OutboundConfig {
    pub fn dialer_proxy(&self) -> Option<&str> {
        match self {
            Self::Native { dialer_proxy, .. }
            | Self::Socks5 { dialer_proxy, .. }
            | Self::Http { dialer_proxy, .. } => dialer_proxy.as_deref(),
        }
    }
    pub fn protocol_name(&self) -> &'static str {
        match self {
            Self::Socks5 { .. } => "SOCKS5",
            Self::Http { .. } => "HTTP",
            Self::Native { config, .. } => match config.protocol {
                Protocol::Tuic => "TUIC",
                Protocol::Hysteria2 => "Hysteria2",
                Protocol::Vless => "VLESS",
                Protocol::Vmess => "VMess",
                Protocol::Shadowsocks => "Shadowsocks",
                Protocol::Trojan => "Trojan",
            },
        }
    }
    pub fn requires_direct_entry(&self) -> bool {
        matches!(self, Self::Native { config, .. } if matches!(config.protocol, Protocol::Tuic | Protocol::Hysteria2))
    }

    /// Resolve relative filesystem paths (such as `tls.ca_file`) against the defining file's directory.
    pub fn resolve_relative_paths(&mut self, base_dir: &std::path::Path) {
        if let Self::Native { config, .. } = self {
            if let Some(tls) = &mut config.tls {
                if let Some(ca_file) = &mut tls.ca_file {
                    if !ca_file.trim().is_empty() {
                        *ca_file = super::resolve(base_dir, ca_file)
                            .to_string_lossy()
                            .into_owned();
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_relative_paths_resolves_ca_file_against_defining_dir() {
        let mut native: OutboundConfig = toml::from_str(
            r#"
            tag = "vless"
            kind = "native"
            [config]
            protocol = "vless"
            server = "example.com"
            port = 443
            uuid = "11111111-1111-1111-1111-111111111111"
            [config.tls]
            server_name = "example.com"
            ca_file = "certs/ca.pem"
            "#,
        )
        .unwrap();
        let base = std::env::temp_dir().join("astra").join("nodes");
        let expected = base.join("certs").join("ca.pem");
        assert!(expected.is_absolute());
        native.resolve_relative_paths(&base);
        let OutboundConfig::Native { config, .. } = &native else {
            unreachable!();
        };
        assert_eq!(
            config
                .tls
                .as_ref()
                .unwrap()
                .ca_file
                .as_deref()
                .map(std::path::Path::new),
            Some(expected.as_path())
        );

        let mut abs = native.clone();
        abs.resolve_relative_paths(&base.join("other"));
        let OutboundConfig::Native { config, .. } = &abs else {
            unreachable!();
        };
        assert_eq!(
            config
                .tls
                .as_ref()
                .unwrap()
                .ca_file
                .as_deref()
                .map(std::path::Path::new),
            Some(expected.as_path())
        );
    }
}
