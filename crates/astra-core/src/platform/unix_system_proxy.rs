//! OS settings are snapshotted before any write and restored on normal shutdown.
use crate::config::ProxyConfig;
use anyhow::{bail, ensure, Context, Result};
use astra_platform::platform::OpenOptionsExt;
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Change {
    apply: Vec<String>,
    restore: Vec<String>,
}
#[derive(Default)]
pub struct Guard {
    changes: Vec<Change>,
    journal: Option<PathBuf>,
    checks: Vec<Check>,
    lease: Option<super::network_recovery::Lease>,
    lock: Option<std::fs::File>,
    #[cfg(target_os = "macos")]
    helper_session: Option<astra_platform::macos_helper::HelperClient>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Snapshot {
    changes: Vec<Change>,
    #[serde(default)]
    checks: Vec<Check>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Check {
    query: Vec<String>,
    before: String,
    expected: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    service_id: Option<String>,
}
impl Check {
    fn verify_target(&self) -> Result<()> {
        if let Some(_id) = &self.service_id {
            #[cfg(target_os = "macos")]
            ensure!(
                self.query
                    .first()
                    .is_some_and(|p| p == "/usr/sbin/networksetup")
                    && super::system_dns::mac_service_id(
                        self.query.get(2).context("missing proxy service")?
                    )? == *_id,
                "proxy network service identity changed"
            );
            #[cfg(not(target_os = "macos"))]
            bail!("macOS proxy snapshot belongs to a different platform");
        }
        Ok(())
    }
}
fn property_query(a: &[String]) -> Result<Vec<String>> {
    ensure!(a.len() >= 3, "invalid proxy operation");
    Ok(if a.first().is_some_and(|v| v == "gsettings") {
        vec![
            a[0].clone(),
            "get".into(),
            a[2].clone(),
            a.get(3).context("missing proxy property")?.clone(),
        ]
    } else {
        let read = match a.get(1).map(String::as_str) {
            Some("-setwebproxy" | "-setwebproxystate") => "-getwebproxy",
            Some("-setsecurewebproxy" | "-setsecurewebproxystate") => "-getsecurewebproxy",
            Some("-setsocksfirewallproxy" | "-setsocksfirewallproxystate") => {
                "-getsocksfirewallproxy"
            }
            Some("-setautoproxystate") => "-getautoproxyurl",
            Some("-setproxyautodiscovery") => "-getproxyautodiscovery",
            _ => bail!("unknown system proxy operation"),
        };
        vec!["/usr/sbin/networksetup".into(), read.into(), a[2].clone()]
    })
}
fn checks_with(
    changes: &[Change],
    mut read: impl FnMut(&[String]) -> Result<String>,
) -> Result<Vec<Check>> {
    let mut checks: Vec<Check> = vec![];
    for change in changes {
        let a = &change.apply;
        let query = property_query(a)?;
        let index = match checks.iter().position(|c| c.query == query) {
            Some(index) => index,
            None => {
                let before = read(&query)?;
                checks.push(Check {
                    query,
                    expected: before.clone(),
                    before,
                    service_id: None,
                });
                checks.len() - 1
            }
        };
        let check = &mut checks[index];
        if a[0] == "gsettings" {
            check.expected = a[4].clone();
            continue;
        }
        let mut values = vec![];
        match a[1].as_str() {
            "-setwebproxy" | "-setsecurewebproxy" | "-setsocksfirewallproxy" => {
                values.push(("Enabled:", "Yes".to_owned()));
                values.push(("Server:", a[3].clone()));
                values.push(("Port:", a[4].clone()));
            }
            "-setproxyautodiscovery" => values.push((
                "Auto Proxy Discovery:",
                if a[3] == "on" { "On" } else { "Off" }.to_owned(),
            )),
            _ => values.push((
                "Enabled:",
                if a[3] == "on" { "Yes" } else { "No" }.to_owned(),
            )),
        }
        for (key, value) in values {
            ensure!(
                check.expected.lines().any(|line| line.starts_with(key)),
                "unexpected macOS proxy query format"
            );
            check.expected = check
                .expected
                .lines()
                .map(|line| {
                    if line.starts_with(key) {
                        format!("{key} {value}")
                    } else {
                        line.to_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
        }
    }
    Ok(checks)
}
fn validate_check(check: &Check) -> Result<()> {
    let q = &check.query;
    let mac = q.len() == 3
        && q[0] == "/usr/sbin/networksetup"
        && matches!(
            q[1].as_str(),
            "-getwebproxy"
                | "-getsecurewebproxy"
                | "-getsocksfirewallproxy"
                | "-getautoproxyurl"
                | "-getproxyautodiscovery"
        );
    let gnome = q.len() == 4
        && q[0] == "gsettings"
        && q[1] == "get"
        && matches!(
            q[2].as_str(),
            "org.gnome.system.proxy"
                | "org.gnome.system.proxy.http"
                | "org.gnome.system.proxy.https"
                | "org.gnome.system.proxy.socks"
                | "org.gnome.system.proxy.ftp"
        )
        && matches!(q[3].as_str(), "mode" | "use-same-proxy" | "host" | "port");
    ensure!(mac || gnome, "unsupported proxy ownership query");
    Ok(())
}
fn command(args: &[String]) -> Result<String> {
    #[cfg(target_os = "macos")]
    if let Some(result) = macos_native::try_read(args) {
        return result;
    }
    let (program, args) = args.split_first().context("empty OS command")?;
    let output = astra_platform::command::output(Command::new(program).args(args))
        .with_context(|| format!("Run {program}"))?;
    let stdout = String::from_utf8(output.stdout)?;
    ensure!(
        output.status.success()
            && !stdout
                .lines()
                .any(|line| line.trim_start().starts_with("** Error:")
                    || line.trim_start().starts_with("Error:")),
        "{program} failed: {}{}",
        String::from_utf8_lossy(&output.stderr),
        stdout
    );
    Ok(stdout.trim().to_owned())
}
fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|v| (*v).to_owned()).collect()
}
fn plan(
    config: &ProxyConfig,
    mut query: impl FnMut(&[String]) -> Result<String>,
) -> Result<Vec<Change>> {
    let Some(settings) = &config.system_proxy else {
        return Ok(vec![]);
    };
    super::mode_config::system_proxy_address(config)?;
    let (http, socks) = super::mode_config::system_proxy_addresses(config)?;
    let mut changes = vec![];
    if cfg!(target_os = "macos") {
        let services = if settings.services.is_empty() {
            query(&args(&[
                "/usr/sbin/networksetup",
                "-listallnetworkservices",
            ]))?
            .lines()
            .skip(1)
            .filter(|s| !s.starts_with('*'))
            .map(str::to_owned)
            .collect()
        } else {
            settings.services.clone()
        };
        ensure!(!services.is_empty(), "no macOS network services found");
        for service in services {
            for (read, write) in [
                ("-getautoproxyurl", "-setautoproxystate"),
                ("-getproxyautodiscovery", "-setproxyautodiscovery"),
            ] {
                let before = query(&args(&["/usr/sbin/networksetup", read, &service]))?;
                let enabled = before.lines().any(|line| {
                    line.trim() == "Enabled: Yes" || line.trim() == "Auto Proxy Discovery: On"
                });
                if !enabled {
                    continue;
                }
                changes.push(Change {
                    apply: args(&["/usr/sbin/networksetup", write, &service, "off"]),
                    restore: args(&["/usr/sbin/networksetup", write, &service, "on"]),
                });
            }
            for (read, set, state, address) in [
                ("-getwebproxy", "-setwebproxy", "-setwebproxystate", http),
                (
                    "-getsecurewebproxy",
                    "-setsecurewebproxy",
                    "-setsecurewebproxystate",
                    http,
                ),
                (
                    "-getsocksfirewallproxy",
                    "-setsocksfirewallproxy",
                    "-setsocksfirewallproxystate",
                    socks,
                ),
            ] {
                let old = query(&args(&["/usr/sbin/networksetup", read, &service]))?;
                let get = |key: &str| {
                    old.lines()
                        .find_map(|line| line.strip_prefix(key))
                        .map(str::trim)
                };
                ensure!(
                    get("Authenticated Proxy Enabled:") != Some("1"),
                    "cannot restore authenticated proxy on {service}; disable it first"
                );
                let raw_host = get("Server:").context("missing proxy Server")?;
                let raw_port = get("Port:").context("missing proxy Port")?;
                let raw_enabled = get("Enabled:") == Some("Yes");
                let Some(address) = address else {
                    if !raw_enabled {
                        continue;
                    }
                    changes.push(Change {
                        apply: args(&["/usr/sbin/networksetup", state, &service, "off"]),
                        restore: args(&["/usr/sbin/networksetup", state, &service, "on"]),
                    });
                    continue;
                };
                let target_host = address.ip().to_string();
                let target_port = address.port().to_string();
                if !raw_enabled && raw_host == target_host && raw_port == target_port {
                    // Endpoint already matches the target while disabled: only toggle
                    // the enable state on apply/restore, avoiding redundant host/port writes.
                    changes.push(Change {
                        apply: args(&["/usr/sbin/networksetup", state, &service, "on"]),
                        restore: args(&["/usr/sbin/networksetup", state, &service, "off"]),
                    });
                    continue;
                }
                // networksetup enables the proxy while setting host/port. Undo order
                // restores the endpoint first, then its original on/off state.
                changes.push(Change {
                    apply: args(&[
                        "/usr/sbin/networksetup",
                        set,
                        &service,
                        &target_host,
                        &target_port,
                    ]),
                    restore: args(&[
                        "/usr/sbin/networksetup",
                        state,
                        &service,
                        if raw_enabled { "on" } else { "off" },
                    ]),
                });
                changes.push(Change {
                    apply: args(&["/usr/sbin/networksetup", state, &service, "on"]),
                    restore: args(&["/usr/sbin/networksetup", set, &service, raw_host, raw_port]),
                });
            }
        }
    } else if cfg!(target_os = "linux") {
        ensure!(
            settings.services.is_empty(),
            "system_proxy.services is macOS-only"
        );
        let mut values = vec![];
        for (schema, address) in [
            ("org.gnome.system.proxy.http", http),
            ("org.gnome.system.proxy.https", http),
            ("org.gnome.system.proxy.socks", socks),
        ] {
            values.push((
                schema,
                "host",
                address
                    .map(|a| format!("'{}'", a.ip()))
                    .unwrap_or_else(|| "''".into()),
            ));
            values.push((
                schema,
                "port",
                address.map(|a| a.port()).unwrap_or(0).to_string(),
            ));
        }
        values.push(("org.gnome.system.proxy.ftp", "host", "''".into()));
        values.push(("org.gnome.system.proxy", "use-same-proxy", "false".into()));
        values.push(("org.gnome.system.proxy", "mode", "'manual'".into()));
        for (schema, key, value) in values {
            let old = query(&args(&["gsettings", "get", schema, key]))
                .context("Linux system_proxy requires a GNOME user D-Bus session")?;
            changes.push(Change {
                apply: args(&["gsettings", "set", schema, key, &value]),
                restore: args(&["gsettings", "set", schema, key, &old]),
            });
        }
    } else {
        bail!("system proxy unsupported");
    }
    Ok(changes)
}

impl Guard {
    pub fn apply(config: &ProxyConfig, journal: &Path) -> Result<Self> {
        if config.system_proxy.is_none() {
            return Ok(Self::default());
        }
        super::network_recovery::ensure()?;
        let lock = ownership_lock(None)?;
        // Restore commands and ownership checks must describe the same read,
        // including when another application edits a setting during startup.
        let mut baseline = std::collections::HashMap::new();
        #[cfg(target_os = "macos")]
        let mut services = std::collections::HashMap::new();
        #[cfg(target_os = "macos")]
        let plan_session = macos_native::ReadSession::open().ok();
        let changes = plan(config, |query| {
            #[cfg(target_os = "macos")]
            if query.len() == 2
                && query[0] == "/usr/sbin/networksetup"
                && query[1] == "-listallnetworkservices"
            {
                if let Some(session) = &plan_session {
                    let value = session.list_manageable_network_services();
                    baseline.insert(query.to_vec(), value.clone());
                    return Ok(value);
                }
            }
            #[cfg(target_os = "macos")]
            if let Some(name) = query.get(2) {
                if !services.contains_key(name) {
                    let id = match &plan_session {
                        Some(session) => session.service_id(name)?,
                        None => super::system_dns::mac_service_id(name)?,
                    };
                    services.insert(name.clone(), id);
                }
            }
            #[cfg(target_os = "macos")]
            let value = match plan_session.as_ref().and_then(|s| s.try_read(query)) {
                Some(result) => result?,
                None => command(query)?,
            };
            #[cfg(not(target_os = "macos"))]
            let value = command(query)?;
            baseline.insert(query.to_vec(), value.clone());
            Ok(value)
        })?;
        if changes.is_empty() {
            return Ok(Self::default());
        }
        let checks = checks_with(&changes, |query| {
            baseline
                .get(query)
                .cloned()
                .context("missing proxy baseline")
        })?;
        #[cfg(target_os = "macos")]
        let checks: Vec<_> = checks
            .into_iter()
            .map(|mut check| -> Result<_> {
                check.service_id = Some(
                    services
                        .get(&check.query[2])
                        .context("missing service identity")?
                        .clone(),
                );
                Ok(check)
            })
            .collect::<Result<_>>()?;
        #[cfg(target_os = "macos")]
        let verify_session = macos_native::ReadSession::open().ok();
        for check in &checks {
            #[cfg(target_os = "macos")]
            match (&verify_session, &check.service_id) {
                (Some(session), Some(id)) => {
                    ensure!(
                        check
                            .query
                            .first()
                            .is_some_and(|p| p == "/usr/sbin/networksetup")
                            && session.service_id(
                                check.query.get(2).context("missing proxy service")?
                            )? == *id,
                        "proxy network service identity changed"
                    );
                }
                _ => check.verify_target()?,
            }
            #[cfg(not(target_os = "macos"))]
            check.verify_target()?;
            #[cfg(target_os = "macos")]
            let current = match verify_session.as_ref().and_then(|s| s.try_read(&check.query)) {
                Some(result) => result?,
                None => command(&check.query)?,
            };
            #[cfg(not(target_os = "macos"))]
            let current = command(&check.query)?;
            ensure!(
                current == check.before,
                "system proxy changed during preparation"
            );
        }
        let snapshot = Snapshot {
            changes: changes.clone(),
            checks: checks.clone(),
        };
        // Crash recovery is experimental: without it the restore plan stays in
        // memory only and an abrupt core exit leaves the settings as applied.
        let recording = super::network_recovery::enabled();
        let lease = if recording {
            let text = toml::to_string(&snapshot)?;
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(journal)
                .with_context(|| format!("system proxy recovery file exists or cannot be created: {}; restore it using --restore-system-proxy before starting", journal.display()))?;
            if let Err(error) = astra_platform::platform::adopt_owner(journal) {
                let _ = std::fs::remove_file(journal);
                return Err(anyhow::Error::new(error)
                    .context("hand the system proxy journal to the invoking user"));
            }
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            astra_platform::storage::sync_directory(
                journal.parent().context("proxy snapshot directory")?,
            )?;
            Some(super::network_recovery::Lease::prepare(
                super::network_recovery::Resource::SystemProxy {
                    path: std::fs::canonicalize(journal)?,
                    snapshot: Some(snapshot.clone()),
                },
            )?)
        } else {
            None
        };
        let mut lock = lock;
        lock.set_len(0)?;
        if recording {
            lock.write_all(
                std::fs::canonicalize(journal)?
                    .as_os_str()
                    .as_encoded_bytes(),
            )?;
        }
        lock.sync_all()?;
        let mut guard = Self {
            changes,
            journal: recording.then(|| journal.to_owned()),
            checks,
            lease,
            lock: Some(lock),
            #[cfg(target_os = "macos")]
            helper_session: None,
        };
        #[cfg(target_os = "macos")]
        {
            if let Some(session) = try_apply_via_macos_helper(&guard.changes) {
                guard.helper_session = Some(session);
            } else {
                apply_changes(&guard.changes)?;
            }
        }
        #[cfg(not(target_os = "macos"))]
        apply_changes(&guard.changes)?;
        if let Some(lease) = &guard.lease {
            lease.commit()?;
        }
        Ok(guard)
    }
    pub fn restore(&mut self) -> Result<()> {
        #[cfg(target_os = "macos")]
        {
            let mut helper_session = self.helper_session.take();
            let mut helper_restored = false;
            let session: std::cell::RefCell<Option<macos_native::ReadSession>> =
                std::cell::RefCell::new(None);
            let restore_result = restore_properties_with_batch_and_verify(
                &self.changes,
                &self.checks,
                |check| {
                    let Some(id) = &check.service_id else {
                        return Ok(());
                    };
                    let mut guard = session.borrow_mut();
                    if guard.is_none() {
                        *guard = macos_native::ReadSession::open().ok();
                    }
                    match guard.as_ref() {
                        Some(s) => {
                            ensure!(
                                check
                                    .query
                                    .first()
                                    .is_some_and(|p| p == "/usr/sbin/networksetup")
                                    && s.service_id(
                                        check.query.get(2).context("missing proxy service")?
                                    )? == *id,
                                "proxy network service identity changed"
                            );
                            Ok(())
                        }
                        None => check.verify_target(),
                    }
                },
                |cmd| {
                    if macos_native::is_read_command(cmd) {
                        let mut guard = session.borrow_mut();
                        if guard.is_none() {
                            *guard = macos_native::ReadSession::open().ok();
                        }
                        if let Some(result) = guard.as_ref().and_then(|s| s.try_read(cmd)) {
                            return result;
                        }
                    } else {
                        *session.borrow_mut() = None;
                    }
                    command(cmd)
                },
                |cmds| {
                    if let Some(client) = helper_session.as_mut() {
                        if let Some(ops) = cmds
                            .iter()
                            .map(|cmd| {
                                astra_platform::macos_helper::HelperProxyOp::from_networksetup_args(
                                    cmd,
                                )
                            })
                            .collect::<Option<Vec<_>>>()
                        {
                            match client.restore_system_proxy(Some(ops)) {
                                Ok(()) => {
                                    helper_restored = true;
                                    *session.borrow_mut() = None;
                                    return Ok(true);
                                }
                                Err(err) => {
                                    tracing::debug!(
                                        %err,
                                        "macos helper proxy restore failed; falling back to networksetup"
                                    );
                                }
                            }
                        }
                    }
                    let applied = macos_native::apply_batch(cmds)?;
                    if applied {
                        *session.borrow_mut() = None;
                    }
                    Ok(applied)
                },
            );
            if !helper_restored {
                if let Some(mut client) = helper_session {
                    // Clear the helper's crash-rollback backup so dropping the session does
                    // not re-apply stale ops after we already verified or fell back.
                    let _ = client.restore_system_proxy(Some(Vec::new()));
                }
            }
            restore_result?;
        }
        #[cfg(not(target_os = "macos"))]
        restore_properties(&self.changes, &self.checks, command)?;
        if let Some(path) = &self.journal {
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        if let Some(lease) = &self.lease {
            lease.complete()?;
        }
        if let Some(lock) = &self.lock {
            lock.set_len(0)?;
            lock.sync_all()?;
        }
        self.lease = None;
        self.journal = None;
        self.changes.clear();
        self.checks.clear();
        self.lock = None;
        Ok(())
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        if let Err(error) = self.restore() {
            if let Some(lease) = &self.lease {
                lease.failed(&error);
            } else if !super::network_recovery::enabled() {
                super::network_recovery::unrecorded_failure(&error);
            }
            tracing::error!(%error, "failed to restore system proxy settings");
        }
    }
}

/// Explicit recovery after SIGKILL/power loss; only expected OS setting commands
/// are accepted, even if the recovery document was manually edited.
pub fn recover(path: &Path) -> Result<()> {
    let snapshot: Snapshot = toml::from_str(std::str::from_utf8(
        &super::network_recovery::read_private(path, 1024 * 1024)?,
    )?)?;
    restore_snapshot(path, &snapshot)
}
fn restore_snapshot(path: &Path, snapshot: &Snapshot) -> Result<()> {
    for change in &snapshot.changes {
        let restore = &change.restore;
        let mac = restore
            .first()
            .is_some_and(|v| v == "/usr/sbin/networksetup")
            && restore.get(1).is_some_and(|v| {
                matches!(
                    v.as_str(),
                    "-setwebproxy"
                        | "-setsecurewebproxy"
                        | "-setsocksfirewallproxy"
                        | "-setsocksfirewallproxystate"
                        | "-setwebproxystate"
                        | "-setsecurewebproxystate"
                        | "-setautoproxystate"
                        | "-setproxyautodiscovery"
                )
            });
        let gnome = restore.first().is_some_and(|v| v == "gsettings")
            && restore.get(1).is_some_and(|v| v == "set")
            && restore
                .get(2)
                .is_some_and(|v| v.starts_with("org.gnome.system.proxy"));
        let valid_arguments = if mac {
            match restore.get(1).map(String::as_str) {
                Some("-setwebproxy" | "-setsecurewebproxy" | "-setsocksfirewallproxy") => {
                    restore.len() == 5
                }
                _ => restore.len() == 4 && matches!(restore[3].as_str(), "on" | "off"),
            }
        } else if gnome {
            restore.len() == 5
                && matches!(
                    restore[2].as_str(),
                    "org.gnome.system.proxy"
                        | "org.gnome.system.proxy.http"
                        | "org.gnome.system.proxy.https"
                        | "org.gnome.system.proxy.socks"
                        | "org.gnome.system.proxy.ftp"
                )
                && matches!(
                    restore[3].as_str(),
                    "mode" | "use-same-proxy" | "host" | "port"
                )
        } else {
            false
        };
        ensure!(
            (mac || gnome) && valid_arguments,
            "unsupported command in recovery file"
        );
    }
    let lock = ownership_lock(Some(path))?;
    Guard {
        changes: snapshot.changes.clone(),
        journal: Some(path.to_owned()),
        checks: snapshot.checks.clone(),
        lease: None,
        lock: Some(lock),
        #[cfg(target_os = "macos")]
        helper_session: None,
    }
    .restore()
}

pub(super) fn recover_owned(path: &Path) -> Result<()> {
    let bytes = super::network_recovery::read_private(path, 1024 * 1024)?;
    let snapshot: Snapshot = toml::from_str(std::str::from_utf8(&bytes)?)?;
    recover_snapshot(path, &snapshot)
}

fn proxy_set_state_op(cmd: &[String]) -> Option<(&str, &'static str)> {
    if cmd.first().map(String::as_str) != Some("/usr/sbin/networksetup") || cmd.len() < 3 {
        return None;
    }
    let state_op = match cmd[1].as_str() {
        "-setwebproxy" => "-setwebproxystate",
        "-setsecurewebproxy" => "-setsecurewebproxystate",
        "-setsocksfirewallproxy" => "-setsocksfirewallproxystate",
        _ => return None,
    };
    Some((cmd[2].as_str(), state_op))
}

fn is_redundant_proxy_state_on(
    cmd: &[String],
    enabled_by_set: &std::collections::HashSet<(&str, &'static str)>,
) -> bool {
    cmd.len() == 4
        && cmd[0] == "/usr/sbin/networksetup"
        && cmd[3] == "on"
        && matches!(
            cmd[1].as_str(),
            "-setwebproxystate" | "-setsecurewebproxystate" | "-setsocksfirewallproxystate"
        )
        && enabled_by_set.contains(&(cmd[2].as_str(), cmd[1].as_str()))
}

#[cfg(target_os = "macos")]
pub(crate) fn apply_macos_native_batch(commands: &[&[String]]) -> Result<bool> {
    macos_native::apply_batch(commands)
}

#[cfg(target_os = "macos")]
fn try_apply_via_macos_helper(
    changes: &[Change],
) -> Option<astra_platform::macos_helper::HelperClient> {
    use astra_platform::macos_helper::{self, HelperClient, HelperProxyOp};
    if unsafe { libc::geteuid() == 0 } || !macos_helper::is_available() {
        return None;
    }
    let apply_ops: Vec<HelperProxyOp> = changes
        .iter()
        .map(|c| HelperProxyOp::from_networksetup_args(&c.apply))
        .collect::<Option<Vec<_>>>()?;
    let restore_ops: Vec<HelperProxyOp> = changes
        .iter()
        .rev()
        .map(|c| HelperProxyOp::from_networksetup_args(&c.restore))
        .collect::<Option<Vec<_>>>()?;
    let mut client = match HelperClient::connect() {
        Ok(client) => client,
        Err(err) => {
            tracing::debug!(%err, "macos helper connect failed; falling back to networksetup");
            return None;
        }
    };
    if let Err(err) = client.apply_system_proxy(apply_ops, restore_ops) {
        tracing::debug!(%err, "macos helper proxy apply failed; falling back to networksetup");
        return None;
    }
    Some(client)
}

fn apply_changes(changes: &[Change]) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let cmds: Vec<&[String]> = changes.iter().map(|c| c.apply.as_slice()).collect();
        if macos_native::apply_batch(&cmds)? {
            return Ok(());
        }
    }
    let mut enabled_by_set = std::collections::HashSet::new();
    for change in changes {
        if is_redundant_proxy_state_on(&change.apply, &enabled_by_set) {
            continue;
        }
        command(&change.apply)?;
        if let Some((svc, state_op)) = proxy_set_state_op(&change.apply) {
            enabled_by_set.insert((svc, state_op));
        }
    }
    Ok(())
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
fn restore_properties(
    changes: &[Change],
    checks: &[Check],
    execute: impl FnMut(&[String]) -> Result<String>,
) -> Result<()> {
    restore_properties_with_batch(changes, checks, execute, |_| Ok(false))
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
fn restore_properties_with_batch(
    changes: &[Change],
    checks: &[Check],
    execute: impl FnMut(&[String]) -> Result<String>,
    batch_write: impl FnMut(&[&[String]]) -> Result<bool>,
) -> Result<()> {
    restore_properties_with_batch_and_verify(
        changes,
        checks,
        |check| check.verify_target(),
        execute,
        batch_write,
    )
}

fn restore_properties_with_batch_and_verify(
    changes: &[Change],
    checks: &[Check],
    mut verify_target: impl FnMut(&Check) -> Result<()>,
    mut execute: impl FnMut(&[String]) -> Result<String>,
    mut batch_write: impl FnMut(&[&[String]]) -> Result<bool>,
) -> Result<()> {
    if checks.is_empty() {
        // Only explicit recovery accepts pre-ownership-check snapshots.
        let cmds: Vec<&[String]> = changes.iter().rev().map(|c| c.restore.as_slice()).collect();
        if !batch_write(&cmds)? {
            for cmd in cmds {
                execute(cmd)?;
            }
        }
        return Ok(());
    }
    let mut groups = vec![Vec::new(); checks.len()];
    for check in checks {
        validate_check(check)?;
    }
    for change in changes.iter().rev() {
        let property = property_query(&change.restore)?;
        let index = checks
            .iter()
            .position(|check| check.query == property)
            .context("system proxy snapshot missing property check")?;
        groups[index].push(&change.restore);
    }
    let mut failures = Vec::new();
    let mut pending = Vec::new();
    for (check, commands) in checks.iter().zip(groups).rev() {
        let precheck: Result<bool> = (|| {
            verify_target(check)?;
            let current = execute(&check.query)?;
            if current == check.before {
                return Ok(false);
            }
            ensure!(
                compatible(&current, &check.before, &check.expected),
                "proxy setting changed externally"
            );
            Ok(true)
        })();
        match precheck {
            Ok(true) => pending.push((check, commands)),
            Ok(false) => {}
            Err(error) => failures.push(format!("{}: {error:#}", check.query.join(" "))),
        }
    }
    if !pending.is_empty() {
        let batch_cmds: Vec<&[String]> = pending
            .iter()
            .flat_map(|(_, commands)| commands.iter().map(|cmd| cmd.as_slice()))
            .collect();
        if batch_write(&batch_cmds)? {
            for (check, _) in pending {
                let verify: Result<()> = (|| {
                    ensure!(
                        execute(&check.query)? == check.before,
                        "proxy restoration readback differs"
                    );
                    Ok(())
                })();
                if let Err(error) = verify {
                    failures.push(format!("{}: {error:#}", check.query.join(" ")));
                }
            }
        } else {
            for (check, commands) in pending {
                let result: Result<()> = (|| {
                    for command in commands {
                        execute(command)?;
                    }
                    ensure!(
                        execute(&check.query)? == check.before,
                        "proxy restoration readback differs"
                    );
                    Ok(())
                })();
                if let Err(error) = result {
                    failures.push(format!("{}: {error:#}", check.query.join(" ")));
                }
            }
        }
    }
    ensure!(
        failures.is_empty(),
        "system proxy restoration incomplete: {}",
        failures.join("; ")
    );
    Ok(())
}

fn compatible(current: &str, before: &str, expected: &str) -> bool {
    if current == before || current == expected {
        return true;
    }
    let current: Vec<_> = current.lines().collect();
    let before: Vec<_> = before.lines().collect();
    let expected: Vec<_> = expected.lines().collect();
    current.len() == before.len()
        && current.len() == expected.len()
        && current
            .iter()
            .zip(before)
            .zip(expected)
            .all(|((actual, before), expected)| *actual == before || *actual == expected)
}
fn ownership_lock(recovery: Option<&Path>) -> Result<std::fs::File> {
    let path = astra_platform::platform::home_dir()?.join(".astra/system-proxy.lock");
    astra_platform::storage::prepare_parent(&path)?;
    if let Ok(metadata) = std::fs::symlink_metadata(&path) {
        ensure!(
            metadata.is_file() && !metadata.file_type().is_symlink(),
            "system proxy lock must be a regular file"
        );
    }
    let mut lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)?;
    super::network_recovery::validate_file(&lock, &path)?;
    lock.try_lock()
        .context("another Astra instance owns system proxy settings")?;
    let mut previous = String::new();
    (&mut lock).take(32769).read_to_string(&mut previous)?;
    ensure!(previous.len() <= 32768, "invalid system proxy owner record");
    if !previous.is_empty() && Path::new(&previous).is_file() {
        ensure!(
            recovery.is_some_and(
                |p| std::fs::canonicalize(p).ok() == std::fs::canonicalize(&previous).ok()
            ),
            "previous system proxy recovery remains pending: {previous}"
        );
    }
    lock.rewind()?;
    Ok(lock)
}

pub(super) fn recover_snapshot(path: &Path, snapshot: &Snapshot) -> Result<()> {
    ensure!(
        !snapshot.checks.is_empty(),
        "legacy proxy snapshot requires explicit --restore-system-proxy"
    );
    for check in &snapshot.checks {
        validate_check(check)?;
        ensure!(
            check.query[0] != "/usr/sbin/networksetup" || check.service_id.is_some(),
            "legacy proxy snapshot lacks macOS service identity; inspect it before explicit --restore-system-proxy"
        );
    }
    restore_snapshot(path, snapshot)
}

#[cfg(target_os = "macos")]
mod macos_native {
    use anyhow::{bail, ensure, Context, Result};
    use std::collections::HashMap;
    use system_configuration::{
        core_foundation::{
            array::CFArray,
            base::{kCFAllocatorDefault, CFRelease, CFType, TCFType, ToVoid},
            boolean::CFBoolean,
            dictionary::{CFDictionary, CFDictionaryCreateMutableCopy, CFMutableDictionary},
            number::CFNumber,
            string::CFString,
        },
        network_configuration::{SCNetworkService, SCNetworkSet},
        preferences::SCPreferences,
        sys::{
            network_configuration::{
                SCNetworkProtocolGetConfiguration, SCNetworkProtocolRef,
                SCNetworkProtocolSetConfiguration, SCNetworkServiceAddProtocolType,
                SCNetworkServiceCopyProtocol, SCNetworkServiceGetEnabled, SCNetworkServiceGetName,
                SCNetworkSetCopyCurrent, SCNetworkSetCopyServices, SCNetworkSetGetServiceOrder,
            },
            preferences::{
                SCPreferencesApplyChanges, SCPreferencesCommitChanges, SCPreferencesGetValue,
                SCPreferencesLock, SCPreferencesUnlock,
            },
            schema_definitions::{kSCEntNetProxies, kSCPrefNetworkServices},
        },
    };

    #[derive(Clone, Copy)]
    enum ProxyKind {
        Http,
        Https,
        Socks,
    }

    impl ProxyKind {
        fn keys(self) -> (&'static str, &'static str, &'static str, &'static str) {
            match self {
                Self::Http => ("HTTPEnable", "HTTPProxy", "HTTPPort", "HTTPUser"),
                Self::Https => ("HTTPSEnable", "HTTPSProxy", "HTTPSPort", "HTTPSUser"),
                Self::Socks => ("SOCKSEnable", "SOCKSProxy", "SOCKSPort", "SOCKSUser"),
            }
        }
    }

    struct NetworkProtocol(SCNetworkProtocolRef);

    impl Drop for NetworkProtocol {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0.cast()) };
            }
        }
    }

    struct PrefsLock(SCPreferences);

    impl Drop for PrefsLock {
        fn drop(&mut self) {
            unsafe {
                SCPreferencesUnlock(self.0.as_concrete_TypeRef());
            }
        }
    }

    struct ServiceEntry {
        service: SCNetworkService,
        id: String,
        name: String,
        enabled: bool,
        has_bsd_device: bool,
    }

    pub(super) struct ReadSession {
        _prefs: SCPreferences,
        services: Vec<ServiceEntry>,
    }

    impl ReadSession {
        pub(super) fn open() -> Result<Self> {
            let prefs = SCPreferences::default(&CFString::new("Astra system proxy"));
            let services = current_set_services(&prefs)?;
            Ok(Self {
                _prefs: prefs,
                services,
            })
        }

        pub(super) fn service_id(&self, name: &str) -> Result<String> {
            let mut matched = None;
            for entry in &self.services {
                if entry.name == name {
                    ensure!(matched.is_none(), "ambiguous macOS network service name");
                    matched = Some(entry.id.clone());
                }
            }
            matched.with_context(|| format!("network service {name} is missing or renamed"))
        }

        fn find_service(&self, name: &str) -> Result<&SCNetworkService> {
            let mut matched = None;
            for entry in &self.services {
                if entry.name == name {
                    ensure!(matched.is_none(), "ambiguous macOS network service name");
                    matched = Some(&entry.service);
                }
            }
            matched.with_context(|| format!("network service {name} is missing or renamed"))
        }

        fn list_all_network_services(&self) -> String {
            let mut lines =
                vec!["An asterisk (*) denotes that a network service is disabled.".to_owned()];
            for entry in &self.services {
                if entry.enabled {
                    lines.push(entry.name.clone());
                } else {
                    lines.push(format!("*{}", entry.name));
                }
            }
            lines.join("\n")
        }

        /// Lists enabled services backed by a BSD device (skipping virtual/empty-device
        /// services like Tailscale when `system_proxy.services` is empty). Falls back to
        /// all enabled services if none carry a BSD device.
        pub(super) fn list_manageable_network_services(&self) -> String {
            let has_any_bsd = self
                .services
                .iter()
                .any(|entry| entry.enabled && entry.has_bsd_device);
            if !has_any_bsd {
                return self.list_all_network_services();
            }
            let mut lines =
                vec!["An asterisk (*) denotes that a network service is disabled.".to_owned()];
            for entry in &self.services {
                if entry.enabled && entry.has_bsd_device {
                    lines.push(entry.name.clone());
                } else {
                    lines.push(format!("*{}", entry.name));
                }
            }
            lines.join("\n")
        }

        pub(super) fn try_read(&self, args: &[String]) -> Option<Result<String>> {
            if args.first().map(String::as_str) != Some("/usr/sbin/networksetup") {
                return None;
            }
            match (args.get(1).map(String::as_str), args.len()) {
                (Some("-listallnetworkservices"), 2) => Some(Ok(self.list_all_network_services())),
                (Some("-getwebproxy"), 3) => {
                    Some(self.find_service(&args[2]).map(|s| format_proxy(s, ProxyKind::Http)))
                }
                (Some("-getsecurewebproxy"), 3) => {
                    Some(self.find_service(&args[2]).map(|s| format_proxy(s, ProxyKind::Https)))
                }
                (Some("-getsocksfirewallproxy"), 3) => {
                    Some(self.find_service(&args[2]).map(|s| format_proxy(s, ProxyKind::Socks)))
                }
                (Some("-getautoproxyurl"), 3) => {
                    Some(self.find_service(&args[2]).map(format_auto_proxy_url))
                }
                (Some("-getproxyautodiscovery"), 3) => {
                    Some(self.find_service(&args[2]).map(format_proxy_auto_discovery))
                }
                _ => None,
            }
        }
    }

    pub(super) fn is_read_command(args: &[String]) -> bool {
        args.first().map(String::as_str) == Some("/usr/sbin/networksetup")
            && matches!(
                (args.get(1).map(String::as_str), args.len()),
                (Some("-listallnetworkservices"), 2)
                    | (
                        Some(
                            "-getwebproxy"
                                | "-getsecurewebproxy"
                                | "-getsocksfirewallproxy"
                                | "-getautoproxyurl"
                                | "-getproxyautodiscovery",
                        ),
                        3,
                    )
            )
    }

    fn current_set_services(prefs: &SCPreferences) -> Result<Vec<ServiceEntry>> {
        let raw_set = unsafe { SCNetworkSetCopyCurrent(prefs.as_concrete_TypeRef()) };
        ensure!(!raw_set.is_null(), "no current macOS network location");
        let set = unsafe { SCNetworkSet::wrap_under_create_rule(raw_set) };
        let raw_services = unsafe { SCNetworkSetCopyServices(set.as_concrete_TypeRef()) };
        ensure!(
            !raw_services.is_null(),
            "current network location has no services"
        );
        let services = unsafe { CFArray::<SCNetworkService>::wrap_under_create_rule(raw_services) };

        let mut order = HashMap::new();
        let raw_order = unsafe { SCNetworkSetGetServiceOrder(set.as_concrete_TypeRef()) };
        if !raw_order.is_null() {
            let ids = unsafe { CFArray::<CFString>::wrap_under_get_rule(raw_order) };
            for (index, id) in ids.iter().enumerate() {
                order.insert(id.to_string(), index);
            }
        }

        let network_services = unsafe {
            let ptr = SCPreferencesGetValue(prefs.as_concrete_TypeRef(), kSCPrefNetworkServices);
            if ptr.is_null() {
                None
            } else {
                CFType::wrap_under_get_rule(ptr).downcast_into::<CFDictionary>()
            }
        };

        let mut entries = Vec::new();
        for service in &services {
            let Some(id) = service.id().map(|id| id.to_string()) else {
                continue;
            };
            if is_hidden_service(network_services.as_ref(), &id) {
                continue;
            }
            let name_ptr = unsafe { SCNetworkServiceGetName(service.as_concrete_TypeRef()) };
            if name_ptr.is_null() {
                continue;
            }
            let name = unsafe { CFString::wrap_under_get_rule(name_ptr) }.to_string();
            let enabled = unsafe { SCNetworkServiceGetEnabled(service.as_concrete_TypeRef()) } != 0;
            let has_bsd_device = service
                .network_interface()
                .and_then(|iface| iface.bsd_name())
                .is_some_and(|bsd| !bsd.to_string().trim().is_empty());
            let rank = order.get(&id).copied().unwrap_or(usize::MAX);
            entries.push((
                rank,
                ServiceEntry {
                    service: service.clone(),
                    id,
                    name,
                    enabled,
                    has_bsd_device,
                },
            ));
        }
        entries.sort_by_key(|(rank, _)| *rank);
        Ok(entries.into_iter().map(|(_, entry)| entry).collect())
    }

    fn is_hidden_service(network_services: Option<&CFDictionary>, id: &str) -> bool {
        let Some(all) = network_services else {
            return false;
        };
        let Some(svc_dict) = dict_find(all, id).and_then(|v| v.downcast_into::<CFDictionary>())
        else {
            return false;
        };
        let Some(iface_dict) =
            dict_find(&svc_dict, "Interface").and_then(|v| v.downcast_into::<CFDictionary>())
        else {
            return false;
        };
        dict_find(&iface_dict, "HiddenConfiguration")
            .and_then(|v| v.downcast_into::<CFBoolean>())
            .is_some_and(bool::from)
    }

    fn find_service_in(entries: &[ServiceEntry], name: &str) -> Result<SCNetworkService> {
        let mut matched = None;
        for entry in entries {
            if entry.name == name {
                ensure!(matched.is_none(), "ambiguous macOS network service name");
                matched = Some(entry.service.clone());
            }
        }
        matched.with_context(|| format!("network service {name} is missing or renamed"))
    }

    fn proxies_dict(service: &SCNetworkService) -> Option<CFDictionary> {
        let raw_proto = unsafe {
            SCNetworkServiceCopyProtocol(service.as_concrete_TypeRef(), kSCEntNetProxies)
        };
        if raw_proto.is_null() {
            return None;
        }
        let proto = NetworkProtocol(raw_proto);
        let raw_cfg = unsafe { SCNetworkProtocolGetConfiguration(proto.0) };
        if raw_cfg.is_null() {
            return None;
        }
        Some(unsafe { CFDictionary::wrap_under_get_rule(raw_cfg) })
    }

    fn dict_find(dict: &CFDictionary, key: &str) -> Option<CFType> {
        let key = CFString::new(key);
        let value = dict.find(key.as_concrete_TypeRef().to_void())?;
        Some(unsafe { CFType::wrap_under_get_rule(*value) })
    }

    fn dict_string(dict: Option<&CFDictionary>, key: &str) -> Option<String> {
        dict_find(dict?, key)?
            .downcast_into::<CFString>()
            .map(|s| s.to_string())
    }

    fn dict_i64(dict: Option<&CFDictionary>, key: &str) -> Option<i64> {
        dict_find(dict?, key)?
            .downcast_into::<CFNumber>()?
            .to_i64()
    }

    fn dict_bool_int(dict: Option<&CFDictionary>, key: &str) -> bool {
        dict_i64(dict, key).is_some_and(|v| v != 0)
    }

    fn format_proxy(service: &SCNetworkService, kind: ProxyKind) -> String {
        let dict = proxies_dict(service);
        let dict_ref = dict.as_ref();
        let (enable_key, host_key, port_key, user_key) = kind.keys();
        let enabled = if dict_bool_int(dict_ref, enable_key) {
            "Yes"
        } else {
            "No"
        };
        let server = dict_string(dict_ref, host_key).unwrap_or_default();
        let port = dict_i64(dict_ref, port_key).unwrap_or(0);
        let auth = if dict_string(dict_ref, user_key).is_some_and(|u| !u.is_empty()) {
            1
        } else {
            0
        };
        format!(
            "Enabled: {enabled}\nServer: {server}\nPort: {port}\nAuthenticated Proxy Enabled: {auth}"
        )
    }

    fn format_auto_proxy_url(service: &SCNetworkService) -> String {
        let dict = proxies_dict(service);
        let dict_ref = dict.as_ref();
        let url = dict_string(dict_ref, "ProxyAutoConfigURLString")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "(null)".to_owned());
        let enabled = if dict_bool_int(dict_ref, "ProxyAutoConfigEnable") {
            "Yes"
        } else {
            "No"
        };
        format!("URL: {url}\nEnabled: {enabled}")
    }

    fn format_proxy_auto_discovery(service: &SCNetworkService) -> String {
        let dict = proxies_dict(service);
        let enabled = if dict_bool_int(dict.as_ref(), "ProxyAutoDiscoveryEnable") {
            "On"
        } else {
            "Off"
        };
        format!("Auto Proxy Discovery: {enabled}")
    }

    pub(super) fn try_read(args: &[String]) -> Option<Result<String>> {
        if !is_read_command(args) {
            return None;
        }
        match ReadSession::open() {
            Ok(session) => session.try_read(args),
            Err(error) => Some(Err(error)),
        }
    }

    fn is_supported_write(cmd: &[String]) -> bool {
        if cmd.first().map(String::as_str) != Some("/usr/sbin/networksetup") {
            return false;
        }
        match (cmd.get(1).map(String::as_str), cmd.len()) {
            (
                Some("-setwebproxy" | "-setsecurewebproxy" | "-setsocksfirewallproxy"),
                5,
            ) => cmd[4].parse::<i32>().is_ok(),
            (
                Some(
                    "-setwebproxystate"
                        | "-setsecurewebproxystate"
                        | "-setsocksfirewallproxystate"
                        | "-setautoproxystate"
                        | "-setproxyautodiscovery",
                ),
                4,
            ) => matches!(cmd[3].as_str(), "on" | "off"),
            _ => false,
        }
    }

    fn ensure_proxies_protocol(service: &SCNetworkService) -> Result<NetworkProtocol> {
        let mut raw_proto = unsafe {
            SCNetworkServiceCopyProtocol(service.as_concrete_TypeRef(), kSCEntNetProxies)
        };
        if raw_proto.is_null() {
            let added = unsafe {
                SCNetworkServiceAddProtocolType(service.as_concrete_TypeRef(), kSCEntNetProxies)
            };
            ensure!(added != 0, "failed to add Proxies protocol to macOS service");
            raw_proto = unsafe {
                SCNetworkServiceCopyProtocol(service.as_concrete_TypeRef(), kSCEntNetProxies)
            };
        }
        ensure!(
            !raw_proto.is_null(),
            "macOS service is missing Proxies protocol"
        );
        Ok(NetworkProtocol(raw_proto))
    }

    fn mutable_proxies_dict(proto: &NetworkProtocol) -> Result<CFMutableDictionary<CFString, CFType>> {
        let raw_cfg = unsafe { SCNetworkProtocolGetConfiguration(proto.0) };
        if raw_cfg.is_null() {
            return Ok(CFMutableDictionary::new());
        }
        let mutable_ref =
            unsafe { CFDictionaryCreateMutableCopy(kCFAllocatorDefault, 0, raw_cfg) };
        ensure!(
            !mutable_ref.is_null(),
            "failed to copy macOS Proxies dictionary"
        );
        Ok(unsafe { CFMutableDictionary::wrap_under_create_rule(mutable_ref) })
    }

    fn set_proxy_endpoint(
        dict: &mut CFMutableDictionary<CFString, CFType>,
        kind: ProxyKind,
        host: &str,
        port: &str,
    ) -> Result<()> {
        let (enable_key, host_key, port_key, _) = kind.keys();
        let port_num: i32 = port.parse().context("invalid proxy port")?;
        dict.set(
            CFString::new(enable_key),
            CFNumber::from(1i32).as_CFType(),
        );
        if host.is_empty() {
            dict.remove(CFString::new(host_key));
        } else {
            dict.set(CFString::new(host_key), CFString::new(host).as_CFType());
        }
        if host.is_empty() && port_num == 0 {
            dict.remove(CFString::new(port_key));
        } else {
            dict.set(
                CFString::new(port_key),
                CFNumber::from(port_num).as_CFType(),
            );
        }
        Ok(())
    }

    fn set_proxy_enable(
        dict: &mut CFMutableDictionary<CFString, CFType>,
        key: &str,
        enabled: bool,
    ) {
        dict.set(
            CFString::new(key),
            CFNumber::from(if enabled { 1i32 } else { 0i32 }).as_CFType(),
        );
    }

    /// Applies all macOS proxy writes in a single `SCPreferences` commit/apply
    /// transaction when running as root. Returns `Ok(false)` when non-root,
    /// unsupported, or `SCPreferencesLock` cannot be acquired so the caller
    /// transparently falls back to `/usr/sbin/networksetup`.
    pub(super) fn apply_batch(commands: &[&[String]]) -> Result<bool> {
        if commands.is_empty() {
            return Ok(true);
        }
        if unsafe { libc::geteuid() != 0 } {
            return Ok(false);
        }
        if !commands.iter().all(|cmd| is_supported_write(cmd)) {
            return Ok(false);
        }
        let prefs = SCPreferences::default(&CFString::new("Astra system proxy"));
        if unsafe { SCPreferencesLock(prefs.as_concrete_TypeRef(), 1) } == 0 {
            return Ok(false);
        }
        let guard = PrefsLock(prefs);
        let entries = current_set_services(&guard.0)?;

        let mut per_service: HashMap<
            String,
            (NetworkProtocol, CFMutableDictionary<CFString, CFType>),
        > = HashMap::new();
        for cmd in commands {
            let service_name = &cmd[2];
            if !per_service.contains_key(service_name) {
                let service = find_service_in(&entries, service_name)?;
                let proto = ensure_proxies_protocol(&service)?;
                let dict = mutable_proxies_dict(&proto)?;
                per_service.insert(service_name.clone(), (proto, dict));
            }
            let (_, dict) = per_service.get_mut(service_name).expect("inserted above");
            match cmd[1].as_str() {
                "-setwebproxy" => set_proxy_endpoint(dict, ProxyKind::Http, &cmd[3], &cmd[4])?,
                "-setsecurewebproxy" => {
                    set_proxy_endpoint(dict, ProxyKind::Https, &cmd[3], &cmd[4])?
                }
                "-setsocksfirewallproxy" => {
                    set_proxy_endpoint(dict, ProxyKind::Socks, &cmd[3], &cmd[4])?
                }
                "-setwebproxystate" => set_proxy_enable(dict, "HTTPEnable", cmd[3] == "on"),
                "-setsecurewebproxystate" => {
                    set_proxy_enable(dict, "HTTPSEnable", cmd[3] == "on")
                }
                "-setsocksfirewallproxystate" => {
                    set_proxy_enable(dict, "SOCKSEnable", cmd[3] == "on")
                }
                "-setautoproxystate" => {
                    set_proxy_enable(dict, "ProxyAutoConfigEnable", cmd[3] == "on")
                }
                "-setproxyautodiscovery" => {
                    set_proxy_enable(dict, "ProxyAutoDiscoveryEnable", cmd[3] == "on")
                }
                _ => bail!("unsupported macOS proxy write command"),
            }
        }
        for (proto, dict) in per_service.values() {
            let ok = unsafe {
                SCNetworkProtocolSetConfiguration(proto.0, dict.as_concrete_TypeRef())
            };
            ensure!(ok != 0, "failed to store macOS proxy configuration");
        }
        ensure!(
            unsafe { SCPreferencesCommitChanges(guard.0.as_concrete_TypeRef()) } != 0,
            "failed to commit macOS system proxy changes"
        );
        ensure!(
            unsafe { SCPreferencesApplyChanges(guard.0.as_concrete_TypeRef()) } != 0,
            "failed to apply macOS system proxy changes"
        );
        drop(guard);
        Ok(true)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use super::super::{
            args, is_redundant_proxy_state_on, plan, proxy_set_state_op, ProxyConfig,
        };
        use std::collections::HashSet;
        use std::process::Command;

        #[test]
        fn scpreferences_matches_networksetup_output_on_macos() {
            let native_started = std::time::Instant::now();
            let session = ReadSession::open().unwrap();
            let native_list = session
                .try_read(&args(&[
                    "/usr/sbin/networksetup",
                    "-listallnetworkservices",
                ]))
                .unwrap()
                .unwrap();
            let mut native_reads = Vec::new();
            for service in native_list
                .lines()
                .skip(1)
                .filter(|line| !line.starts_with('*'))
            {
                for op in [
                    "-getwebproxy",
                    "-getsecurewebproxy",
                    "-getsocksfirewallproxy",
                    "-getautoproxyurl",
                    "-getproxyautodiscovery",
                ] {
                    let native = session
                        .try_read(&args(&["/usr/sbin/networksetup", op, service]))
                        .unwrap()
                        .unwrap();
                    native_reads.push((service.to_owned(), op, native));
                }
            }
            let native_elapsed = native_started.elapsed();
            assert!(
                native_elapsed < std::time::Duration::from_millis(250),
                "native SCPreferences reads took {native_elapsed:?}"
            );

            let cli_list = String::from_utf8(
                Command::new("/usr/sbin/networksetup")
                    .arg("-listallnetworkservices")
                    .output()
                    .unwrap()
                    .stdout,
            )
            .unwrap();
            assert_eq!(native_list, cli_list.trim());

            for (service, op, native) in native_reads {
                let cli = String::from_utf8(
                    Command::new("/usr/sbin/networksetup")
                        .args([op, &service])
                        .output()
                        .unwrap()
                        .stdout,
                )
                .unwrap();
                assert_eq!(native, cli.trim(), "mismatch for {op} on {service}");
            }
        }

        #[test]
        fn plan_skips_already_disabled_autoproxy_and_detects_redundant_state_on() {
            let config: ProxyConfig = toml::from_str(
                "mixed_listen='127.0.0.1:7891'\n[system_proxy]\nservices=['Wi-Fi']\n[[outbounds]]\nkind='socks5'\ntag='node'\nserver='127.0.0.1:7890'\n",
            )
            .unwrap();
            let changes = plan(&config, |cmd| {
                Ok(match cmd[1].as_str() {
                    "-getautoproxyurl" => "URL: (null)\nEnabled: No".into(),
                    "-getproxyautodiscovery" => "Auto Proxy Discovery: Off".into(),
                    _ => "Enabled: No\nServer: 127.0.0.1\nPort: 7890\nAuthenticated Proxy Enabled: 0".into(),
                })
            })
            .unwrap();
            assert_eq!(changes.len(), 6);
            assert!(changes
                .iter()
                .all(|c| !c.apply[1].contains("auto")));

            let mut enabled_by_set = HashSet::new();
            let mut executed = Vec::new();
            for change in &changes {
                if is_redundant_proxy_state_on(&change.apply, &enabled_by_set) {
                    continue;
                }
                executed.push(change.apply.clone());
                if let Some((svc, op)) = proxy_set_state_op(&change.apply) {
                    enabled_by_set.insert((svc, op));
                }
            }
            assert_eq!(executed.len(), 3);
        }
    }
}

#[cfg(test)]
#[path = "../test/platform_unix_system_proxy_test.rs"]
mod tests;
