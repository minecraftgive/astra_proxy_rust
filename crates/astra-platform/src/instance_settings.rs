use crate::storage;
use anyhow::{ensure, Context, Result};
use astra_model::config::{proxy::ProxyConfig, server::Config as ServerConfig};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstanceKind {
    Client,
    Server,
}

pub fn path_in(root: &Path, profile: &Path) -> Result<PathBuf> {
    Ok(storage::runtime_path_in(root, profile, "settings")?.with_extension("toml"))
}

fn read(path: &Path) -> Result<Option<String>> {
    match storage::read_bounded(path, 64 * 1024) {
        Ok(data) => Ok(Some(String::from_utf8(data)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

// Each file is a complete set of instance settings. Missing keys use the
// model defaults, never stale values from an imported profile.
macro_rules! settings {
    ($name:ident, $config:ty, $($key:ident : $ty:ty),+ $(,)?) => {
        #[derive(serde::Serialize, serde::Deserialize)]
        #[serde(default, deny_unknown_fields)]
        pub struct $name {
            pub auto_start: bool,
            $(pub $key: $ty,)+
        }
        impl Default for $name {
            fn default() -> Self {
                let config: $config = toml::from_str("").expect("empty profile has model defaults");
                Self::from_config(&config)
            }
        }
        impl $name {
            fn from_config(config: &$config) -> Self {
                Self { auto_start: config.auto_start, $($key: config.$key.clone(),)+ }
            }
            pub fn load(root: &Path, profile: &Path) -> Result<Option<Self>> {
                let path = path_in(root, profile)?;
                read(&path)?.map(|s| toml::from_str(&s).with_context(|| format!("invalid settings {}", path.display()))).transpose()
            }
            pub fn apply(root: &Path, profile: &Path, config: &mut $config) -> Result<()> {
                if let Some(settings) = Self::load(root, profile)? {
                    config.auto_start = settings.auto_start;
                    $(config.$key = settings.$key;)+
                }
                Ok(())
            }
            fn split(doc: &mut toml_edit::DocumentMut) -> Result<String> {
                let config: $config = toml::from_str(&doc.to_string())?;
                doc.remove("auto_start");
                $(doc.remove(stringify!($key));)+
                Ok(toml::to_string_pretty(&Self::from_config(&config))?)
            }
        }
    }
}
settings!(Client, ProxyConfig,
    watch_config: bool, experimental: astra_model::config::proxy::Experimental,
    connect_timeout_secs: u64, diagnostic_connect_timeout_secs: u64,
    shutdown_timeout_secs: u64, max_connections: usize, max_udp_flows: usize,
    udp_targets_per_association: usize, udp_idle_timeout_secs: u64, decision_cache_ttl_secs: u64,
);
settings!(Server, ServerConfig,
    max_connections: usize, max_udp_flows: usize, handshake_timeout_secs: u64,
    connect_timeout_secs: u64, idle_timeout_secs: u64, shutdown_timeout_secs: u64,
);

impl Client {
    pub fn set_auto_start(root: &Path, profile: &Path, enabled: bool) -> Result<PathBuf> {
        let path = path_in(root, profile)?;
        let existing = read(&path)?;
        let mut doc = existing
            .unwrap_or_default()
            .parse::<toml_edit::DocumentMut>()
            .with_context(|| format!("invalid settings {}", path.display()))?;
        doc["auto_start"] = toml_edit::value(enabled);
        let rendered = doc.to_string();
        let _: Self = toml::from_str(&rendered)
            .with_context(|| format!("invalid settings {}", path.display()))?;
        storage::atomic_write(&path, rendered.as_bytes(), storage::WritePolicy::runtime())?;
        Ok(path)
    }
}

pub fn auto_start(root: &Path, profile: &Path, kind: InstanceKind, legacy: bool) -> Result<bool> {
    Ok(match kind {
        InstanceKind::Client => Client::load(root, profile)?.map(|s| s.auto_start),
        InstanceKind::Server => Server::load(root, profile)?.map(|s| s.auto_start),
    }
    .unwrap_or(legacy))
}

pub fn migrate(root: &Path, profile: &Path, kind: InstanceKind) -> Result<PathBuf> {
    let path = path_in(root, profile)?;
    let original = storage::read_bounded(profile, astra_model::config::DOCUMENT_LIMIT as u64)?;
    let mut doc = std::str::from_utf8(&original)?.parse::<toml_edit::DocumentMut>()?;
    let before = doc.to_string();
    let settings = match kind {
        InstanceKind::Client => Client::split(&mut doc)?,
        InstanceKind::Server => Server::split(&mut doc)?,
    };
    let after = doc.to_string();
    if let Some(old) = read(&path)? {
        ensure!(
            before == after || old == settings,
            "settings already exist at {}, resolve conflicting profile values first",
            path.display()
        );
    } else {
        storage::atomic_write(&path, settings.as_bytes(), storage::WritePolicy::runtime())?;
    }
    if before != after {
        ensure!(
            std::fs::read(profile)? == original,
            "profile changed during migration"
        );
        storage::atomic_write_default(profile, after.as_bytes())?;
    }
    Ok(path)
}

pub fn command(kind: InstanceKind) -> Result<bool> {
    let mut args = std::env::args_os().skip(1);
    let Some(action) = args.next() else {
        return Ok(false);
    };
    if action != "--settings-path" && action != "--migrate-settings" {
        return Ok(false);
    }
    let profile = PathBuf::from(args.next().context("expected profile path")?);
    ensure!(args.next().is_none(), "expected one profile path");
    let root = storage::runtime_root()?;
    let path = if action == "--settings-path" {
        path_in(&root, &profile)?
    } else {
        migrate(&root, &profile, kind)?
    };
    println!("{}", path.display());
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn migration_preserves_static_fields_and_isolates_instances() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let profile = root.join("client.toml");
        fs::write(&profile, "auto_start = true\nwatch_config = true\nmax_connections = 512\n# keep\nmixed_listen = '127.0.0.1:7890'\n[experimental]\nnetwork_recovery = true\n[dns]\nipv6 = false\n")?;
        let file = migrate(root, &profile, InstanceKind::Client)?;
        let clean = fs::read_to_string(&profile)?;
        assert!(clean.contains("# keep"));
        assert!(!clean.contains("auto_start") && !clean.contains("network_recovery"));
        let mut config: ProxyConfig = toml::from_str(&clean)?;
        Client::apply(root, &profile, &mut config)?;
        assert!(config.watch_config && config.experimental.network_recovery);
        assert_eq!(config.max_connections, 512);
        assert!(!config.dns.as_ref().unwrap().ipv6);
        assert!(auto_start(root, &profile, InstanceKind::Client, false)?);
        assert!(!auto_start(
            root,
            &root.join("other.toml"),
            InstanceKind::Client,
            false
        )?);
        fs::write(&file, "watch_config = false\n")?;
        migrate(root, &profile, InstanceKind::Client)?;
        Client::apply(root, &profile, &mut config)?;
        assert!(!config.watch_config && !config.auto_start);
        assert_eq!(config.max_connections, 4096);
        fs::write(&file, "watch_config = 1")?;
        assert!(Client::apply(root, &profile, &mut config).is_err());
        Ok(())
    }

    #[test]
    fn server_conflict_does_not_overwrite_either_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let profile = root.join("server.toml");
        fs::write(
            &profile,
            "idle_timeout_secs = 42\nallow_private_targets = true\n",
        )?;
        let file = migrate(root, &profile, InstanceKind::Server)?;
        let mut config: ServerConfig = toml::from_str(&fs::read_to_string(&profile)?)?;
        Server::apply(root, &profile, &mut config)?;
        assert_eq!(config.idle_timeout_secs, 42);
        assert!(config.allow_private_targets);
        let prior = fs::read(&file)?;
        fs::write(&profile, "auto_start = true")?;
        assert!(migrate(root, &profile, InstanceKind::Server).is_err());
        assert_eq!(prior, fs::read(file)?);
        assert_eq!(fs::read_to_string(profile)?, "auto_start = true");
        Ok(())
    }

    #[test]
    fn set_auto_start_creates_and_updates_while_preserving_other_keys() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let profile = root.join("client.toml");

        // Creating a new settings file from scratch.
        let path = Client::set_auto_start(root, &profile, true)?;
        assert!(path.exists());
        assert!(auto_start(root, &profile, InstanceKind::Client, false)?);

        // Updating an existing settings file preserves other keys and comments.
        fs::write(
            &path,
            "# keep comment\nauto_start = true\nwatch_config = true\nmax_connections = 1024\n",
        )?;
        let updated_path = Client::set_auto_start(root, &profile, false)?;
        assert_eq!(updated_path, path);
        assert!(!auto_start(root, &profile, InstanceKind::Client, true)?);

        let raw = fs::read_to_string(&path)?;
        assert!(raw.contains("# keep comment"));
        let loaded = Client::load(root, &profile)?.expect("settings should exist");
        assert!(!loaded.auto_start);
        assert!(loaded.watch_config);
        assert_eq!(loaded.max_connections, 1024);

        // Rejects invalid existing settings without clobbering.
        fs::write(&path, "unknown_key = true\n")?;
        assert!(Client::set_auto_start(root, &profile, true).is_err());
        assert_eq!(fs::read_to_string(&path)?, "unknown_key = true\n");
        Ok(())
    }
}
