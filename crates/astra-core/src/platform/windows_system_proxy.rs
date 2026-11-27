//! Current-user WinINet LAN proxy with durable recovery and exclusive ownership.
use crate::config::ProxyConfig;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use windows_sys::Win32::{Foundation::GlobalFree, Networking::WinInet::*};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    flags: u32,
    server: Option<String>,
    bypass: Option<String>,
    auto_config_url: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Snapshot {
    provider: String,
    version: u32,
    #[serde(default)]
    token: Option<uuid::Uuid>,
    original: Settings,
    #[serde(default)]
    expected: Option<Settings>,
}
#[derive(Default)]
pub struct Guard {
    original: Option<Settings>,
    journal: Option<PathBuf>,
    lock: Option<File>,
    monitor: Option<Monitor>,
    expected: Option<Settings>,
    lease: Option<super::network_recovery::Lease>,
}

// Stop and join before restoring settings so a pending repair cannot undo restore.
struct Monitor {
    stop: std::sync::mpsc::Sender<()>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Drop for Monitor {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
const PROXY_OPTIONS: [u32; 4] = [
    INTERNET_PER_CONN_FLAGS,
    INTERNET_PER_CONN_PROXY_SERVER,
    INTERNET_PER_CONN_PROXY_BYPASS,
    INTERNET_PER_CONN_AUTOCONFIG_URL,
];
fn matches_option(actual: &Settings, expected: &Settings, opt: u32) -> bool {
    let (left, right) = match opt {
        INTERNET_PER_CONN_FLAGS => return actual.flags == expected.flags,
        INTERNET_PER_CONN_PROXY_SERVER => (&actual.server, &expected.server),
        INTERNET_PER_CONN_PROXY_BYPASS => (&actual.bypass, &expected.bypass),
        INTERNET_PER_CONN_AUTOCONFIG_URL => (&actual.auto_config_url, &expected.auto_config_url),
        _ => unreachable!("unknown WinINet option"),
    };
    left.as_deref().unwrap_or("") == right.as_deref().unwrap_or("")
}
fn matches_expected(actual: &Settings, expected: &Settings) -> bool {
    PROXY_OPTIONS
        .iter()
        .all(|&opt| matches_option(actual, expected, opt))
}
fn restore_options(
    original: &Settings,
    expected: Option<&Settings>,
    read: impl Fn() -> Result<Settings>,
    mut write_option: impl FnMut(u32) -> Result<()>,
) -> Result<()> {
    let mut failures = Vec::new();
    for opt in PROXY_OPTIONS.into_iter().rev() {
        let result: Result<()> = (|| {
            let actual = read()?;
            if matches_option(&actual, original, opt) {
                return Ok(());
            }
            ensure!(
                expected.is_none_or(|value| matches_option(&actual, value, opt)),
                "changed externally"
            );
            write_option(opt)?;
            ensure!(
                matches_option(&read()?, original, opt),
                "restoration readback failed"
            );
            Ok(())
        })();
        if let Err(error) = result {
            failures.push(format!("WinINet option {opt}: {error:#}"));
        }
    }
    ensure!(
        failures.is_empty(),
        "Windows proxy restoration incomplete: {}",
        failures.join("; ")
    );
    Ok(())
}
fn monitor(expected: Settings) -> Result<Monitor> {
    let (stop, receiver) = std::sync::mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("system-proxy-monitor".into())
        .spawn(move || {
            while matches!(
                receiver.recv_timeout(std::time::Duration::from_secs(10)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ) {
                match query(INTERNET_PER_CONN_FLAGS_UI).or_else(|_| query(INTERNET_PER_CONN_FLAGS)) {
                    Ok(actual) if matches_expected(&actual, &expected) => continue,
                    Ok(_) => { tracing::warn!("Windows system proxy settings changed externally; preserving the change"); break; },
                    Err(error) => {
                        tracing::warn!(%error, "failed to check Windows system proxy; retrying next interval");
                        continue;
                    }
                }
            }
        })?;
    Ok(Monitor {
        stop,
        thread: Some(thread),
    })
}

fn option(option: u32) -> INTERNET_PER_CONN_OPTIONW {
    INTERNET_PER_CONN_OPTIONW {
        dwOption: option,
        ..Default::default()
    }
}
fn list(options: &mut [INTERNET_PER_CONN_OPTIONW]) -> INTERNET_PER_CONN_OPTION_LISTW {
    INTERNET_PER_CONN_OPTION_LISTW {
        dwSize: std::mem::size_of::<INTERNET_PER_CONN_OPTION_LISTW>() as u32,
        pszConnection: std::ptr::null_mut(), // LAN/current user, not a RAS/VPN connection.
        dwOptionCount: options.len() as u32,
        pOptions: options.as_mut_ptr(),
        ..Default::default()
    }
}
fn query(flags_option: u32) -> Result<Settings> {
    let mut options = [
        option(flags_option),
        option(INTERNET_PER_CONN_PROXY_SERVER),
        option(INTERNET_PER_CONN_PROXY_BYPASS),
        option(INTERNET_PER_CONN_AUTOCONFIG_URL),
    ];
    let mut list = list(&mut options);
    let mut size = list.dwSize;
    let ok = unsafe {
        InternetQueryOptionW(
            std::ptr::null(),
            INTERNET_OPTION_PER_CONNECTION_OPTION,
            (&mut list as *mut INTERNET_PER_CONN_OPTION_LISTW).cast(),
            &mut size,
        )
    };
    let error = std::io::Error::last_os_error();
    // WinINet allocates returned strings with GlobalAlloc, including empty values.
    let mut strings = Vec::new();
    for option in &options[1..] {
        let pointer = unsafe { option.Value.pszValue };
        if pointer.is_null() {
            strings.push(None);
            continue;
        }
        let mut len = 0;
        unsafe {
            while *pointer.add(len) != 0 {
                len += 1;
            }
            strings.push(Some(String::from_utf16_lossy(std::slice::from_raw_parts(
                pointer, len,
            ))));
            GlobalFree(pointer.cast());
        }
    }
    ensure!(ok != 0, "read Windows LAN proxy settings: {error}");
    Ok(Settings {
        flags: unsafe { options[0].Value.dwValue },
        server: strings[0].clone(),
        bypass: strings[1].clone(),
        auto_config_url: strings[2].clone(),
    })
}
fn wide(value: &Option<String>) -> Result<Option<Vec<u16>>> {
    value
        .as_ref()
        .map(|value| {
            ensure!(
                !value.contains('\0') && value.len() <= 65536,
                "invalid Windows proxy setting string"
            );
            Ok(value.encode_utf16().chain(Some(0)).collect())
        })
        .transpose()
}
fn write(settings: &Settings, only: Option<u32>) -> Result<()> {
    let mut strings = [
        wide(&settings.server)?,
        wide(&settings.bypass)?,
        wide(&settings.auto_config_url)?,
    ];
    let mut options = PROXY_OPTIONS.map(option);
    options[0].Value.dwValue = settings.flags;
    for (option, value) in options[1..].iter_mut().zip(&mut strings) {
        option.Value.pszValue = value
            .as_mut()
            .map_or(std::ptr::null_mut(), |v| v.as_mut_ptr());
    }
    let selected = match only {
        Some(opt) => std::slice::from_mut(
            options
                .iter_mut()
                .find(|v| v.dwOption == opt)
                .context("unknown WinINet option")?,
        ),
        None => &mut options[..],
    };
    let mut list = list(selected);
    let ok = unsafe {
        InternetSetOptionW(
            std::ptr::null(),
            INTERNET_OPTION_PER_CONNECTION_OPTION,
            (&mut list as *mut INTERNET_PER_CONN_OPTION_LISTW).cast(),
            list.dwSize,
        )
    };
    ensure!(
        ok != 0,
        "write Windows LAN proxy settings: {} (option index {})",
        std::io::Error::last_os_error(),
        list.dwOptionError
    );
    for flag in [INTERNET_OPTION_SETTINGS_CHANGED, INTERNET_OPTION_REFRESH] {
        let ok = unsafe { InternetSetOptionW(std::ptr::null(), flag, std::ptr::null(), 0) };
        ensure!(
            ok != 0,
            "notify Windows proxy change: {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    path: PathBuf,
    token: uuid::Uuid,
}

fn lock() -> Result<(File, String)> {
    let directory = astra_platform::platform::home_dir()?.join(".astra");
    std::fs::create_dir_all(&directory)?;
    // The file contains only a journal path, never credentials. Exclusive sharing
    // provides a kernel lock across processes and sessions of the current user.
    let path = directory.join("system-proxy.lock");
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path)
        .context("another Astra instance is managing this user's Windows proxy")?;
    super::network_recovery::validate_file(&file, &path)?;
    let mut previous = String::new();
    ensure!(
        file.metadata()?.len() <= 512 * 1024,
        "oversize Windows proxy ownership marker"
    );
    file.read_to_string(&mut previous)?;
    file.seek(SeekFrom::Start(0))?;
    Ok((file, previous))
}

fn owns_snapshot(marker: &str, path: &Path, snapshot: &Snapshot) -> Result<bool> {
    if marker.is_empty() {
        return Ok(snapshot.version == 1);
    }
    if marker.starts_with('{') {
        let claim: Claim = serde_json::from_str(marker)?;
        ensure!(
            Some(claim.token) == snapshot.token && claim.path == path,
            "another Windows proxy recovery owns this setting"
        );
    } else {
        ensure!(
            snapshot.version == 1
                && (Path::new(marker) == path
                    || std::fs::canonicalize(marker)? == std::fs::canonicalize(path)?),
            "an earlier Windows proxy snapshot is pending: {marker}"
        );
    }
    Ok(true)
}

impl Guard {
    pub fn apply(config: &ProxyConfig, journal: &Path) -> Result<Self> {
        let Some(settings) = &config.system_proxy else {
            return Ok(Self::default());
        };
        ensure!(
            settings.services.is_empty(),
            "system_proxy.services is macOS-only"
        );
        super::mode_config::system_proxy_address(config)?;
        let (http, socks) = super::mode_config::system_proxy_addresses(config)?;
        // Windows manual HTTP proxy uses a single host:port endpoint.
        // Keep SOCKS-only configuration explicitly typed, never treat it as HTTP.
        let server = match (http, socks) {
            (Some(address), _) => address.to_string(),
            (None, Some(address)) => format!("socks={address}"),
            (None, None) => unreachable!("listener validated above"),
        };
        super::network_recovery::ensure()?;
        let (mut lock, previous) = lock()?;
        ensure!(
            previous.is_empty(),
            "previous Windows proxy restoration remains pending: {previous}"
        );
        let original =
            query(INTERNET_PER_CONN_FLAGS_UI).or_else(|_| query(INTERNET_PER_CONN_FLAGS))?;
        let expected = Settings {
            flags: PROXY_TYPE_DIRECT | PROXY_TYPE_PROXY,
            server: Some(server),
            bypass: Some("<local>".into()),
            auto_config_url: Some(String::new()),
        };
        let token = uuid::Uuid::new_v4();
        let snapshot = Snapshot {
            provider: "windows-wininet-lan".into(),
            version: 2,
            token: Some(token),
            original: original.clone(),
            expected: Some(expected.clone()),
        };
        // Crash recovery is experimental: without it the original settings
        // stay in memory only and an abrupt core exit leaves them as applied.
        let recording = super::network_recovery::enabled();
        let lease = if recording {
            ensure!(
                !journal.try_exists()?,
                "proxy snapshot already exists: {}",
                journal.display()
            );
            let path = journal_path(journal)?;
            let marker = serde_json::to_vec(&Claim {
                path: path.clone(),
                token,
            })?;
            let lease = super::network_recovery::Lease::prepare(
                super::network_recovery::Resource::SystemProxy {
                    path,
                    snapshot: Some(snapshot.clone()),
                },
            )?;
            let created = (|| -> Result<File> {
                lock.write_all(&marker)?;
                lock.sync_all()?;
                Ok(OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(journal)?)
            })();
            let mut file = match created {
                Ok(file) => file,
                Err(error) => {
                    lock.set_len(0)?;
                    lock.sync_all()?;
                    lease.complete()?;
                    return Err(error);
                }
            };
            let saved = (|| -> Result<()> {
                astra_platform::platform::set_private(journal, 0o600)?;
                file.write_all(toml::to_string(&snapshot)?.as_bytes())?;
                file.sync_all()?;
                Ok(())
            })();
            drop(file);
            if let Err(error) = saved {
                std::fs::remove_file(journal)?;
                lock.set_len(0)?;
                lock.sync_all()?;
                lease.complete()?;
                return Err(error);
            }
            Some(lease)
        } else {
            None
        };
        let mut guard = Self {
            original: Some(original),
            journal: recording.then(|| journal.to_owned()),
            lock: Some(lock),
            monitor: None,
            expected: Some(expected.clone()),
            lease,
        };
        if let Some(lease) = &guard.lease {
            if let Err(error) = lease.commit() {
                guard.original = None;
                return Err(error);
            }
        }
        write(&expected, None)?;
        guard.monitor = Some(monitor(expected)?);
        Ok(guard)
    }
    pub fn restore(&mut self) -> Result<()> {
        drop(self.monitor.take());
        if let Some(original) = &self.original {
            let read =
                || query(INTERNET_PER_CONN_FLAGS_UI).or_else(|_| query(INTERNET_PER_CONN_FLAGS));
            restore_options(original, self.expected.as_ref(), read, |opt| {
                write(original, Some(opt))
            })?;
            if let Some(path) = &self.journal {
                match std::fs::remove_file(path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
            }
            if let Some(lock) = &mut self.lock {
                lock.set_len(0)?;
                lock.sync_all()?;
            }
            if let Some(lease) = &self.lease {
                lease.complete()?;
            }
            self.lease = None;
            self.original = None;
            self.journal = None;
            self.lock = None;
        }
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
            tracing::error!(%error, "Windows proxy recovery remains pending");
        }
    }
}
pub fn recover(path: &Path) -> Result<()> {
    let text = super::network_recovery::read_private(path, 1024 * 1024)?;
    let snapshot: Snapshot = toml::from_str(std::str::from_utf8(&text)?)?;
    restore_snapshot(path, &snapshot)
}
fn journal_path(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    Ok(
        std::fs::canonicalize(absolute.parent().context("proxy snapshot directory")?)?
            .join(absolute.file_name().context("proxy snapshot name")?),
    )
}
fn restore_snapshot(path: &Path, snapshot: &Snapshot) -> Result<()> {
    ensure!(
        ((snapshot.version == 1 && snapshot.token.is_none())
            || (snapshot.version == 2 && snapshot.token.is_some() && snapshot.expected.is_some()))
            && snapshot.provider == "windows-wininet-lan",
        "unsupported Windows proxy recovery document"
    );
    let (lock, marker) = lock()?;
    if !owns_snapshot(&marker, &journal_path(path)?, snapshot)? {
        ensure!(
            !path.try_exists()?,
            "Windows proxy recovery marker missing; preserving snapshot"
        );
        return Ok(());
    }
    Guard {
        original: Some(snapshot.original.clone()),
        journal: Some(path.to_owned()),
        lock: Some(lock),
        monitor: None,
        expected: snapshot.expected.clone(),
        lease: None,
    }
    .restore()
}
pub(super) fn recover_snapshot(path: &Path, snapshot: &Snapshot) -> Result<()> {
    ensure!(
        snapshot.expected.is_some(),
        "legacy proxy snapshot requires explicit --restore-system-proxy"
    );
    restore_snapshot(path, snapshot)
}
pub(super) fn recover_prepared(path: &Path, snapshot: &Snapshot) -> Result<()> {
    if snapshot.version != 2 {
        return recover_snapshot(path, snapshot);
    }
    ensure!(
        snapshot.provider == "windows-wininet-lan"
            && snapshot.token.is_some()
            && snapshot.expected.is_some(),
        "unsupported Windows proxy recovery document"
    );
    let (lock, marker) = lock()?;
    if owns_snapshot(&marker, &journal_path(path)?, snapshot)? {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        lock.set_len(0)?;
        lock.sync_all()?;
    }
    Ok(())
}
/// Automatic recovery requires the expected value; legacy records stay manual.
pub(super) fn recover_owned(path: &Path) -> Result<()> {
    let bytes = super::network_recovery::read_private(path, 1024 * 1024)?;
    let snapshot: Snapshot = toml::from_str(std::str::from_utf8(&bytes)?)?;
    ensure!(
        snapshot.expected.is_some(),
        "legacy proxy snapshot requires explicit --restore-system-proxy"
    );
    recover(path)
}

#[cfg(test)]
#[path = "../test/platform_windows_system_proxy_ownership_test.rs"]
mod ownership_tests;
