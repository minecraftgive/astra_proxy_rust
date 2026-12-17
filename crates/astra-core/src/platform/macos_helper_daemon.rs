//! macOS persistent privileged helper daemon (`astra-core --macos-helper-daemon`).
//!
//! Runs as root under launchd (or rootless in tests via `ASTRA_HELPER_SOCK`) and
//! executes narrowly-scoped `utun`, route, `SCPreferences` proxy, and `SCPreferences`
//! DNS operations on behalf of authenticated local `astra-core` sessions.
#![cfg(target_os = "macos")]

use anyhow::{bail, Context, Result};
use astra_platform::macos_helper::{
    self, HelperDnsOp, HelperHandlers, HelperProxyOp, HelperRoute, OpenedUtun, UtunSpec,
};
use std::{
    ffi::OsStr,
    io,
    os::fd::{FromRawFd, IntoRawFd, OwnedFd},
    path::PathBuf,
    sync::Arc,
};

/// Returns `Some` only when this process was launched as `--macos-helper-daemon`.
pub fn entry() -> Option<Result<()>> {
    let socket = match parse_args(std::env::args_os().skip(1))? {
        Ok(socket) => socket,
        Err(error) => return Some(Err(error)),
    };
    Some(run(socket))
}

fn parse_args<I>(args: I) -> Option<Result<PathBuf>>
where
    I: IntoIterator<Item = std::ffi::OsString>,
{
    let mut args = args.into_iter();
    if args.next()? != OsStr::new("--macos-helper-daemon") {
        return None;
    }
    Some((|| {
        let mut socket = None;
        while let Some(flag) = args.next() {
            if flag == OsStr::new("--socket") && socket.is_none() {
                let raw = args.next().context("expected --socket <path>")?;
                socket = Some(PathBuf::from(raw));
            } else {
                bail!("unexpected --macos-helper-daemon argument");
            }
        }
        Ok(socket.unwrap_or_else(macos_helper::socket_path))
    })())
}

fn run(socket_path: PathBuf) -> Result<()> {
    let _ = astra_platform::logging::init();
    tracing::info!(socket = %socket_path.display(), "starting macOS privileged helper daemon");
    macos_helper::run_daemon(&socket_path, Arc::new(MacosHelperHandlers))
        .with_context(|| format!("run macOS helper daemon on {}", socket_path.display()))
}

/// Production [`HelperHandlers`] implementation backed by `tun-rs`, `/sbin/route`,
/// and native `SCPreferences` batch commits.
pub(crate) struct MacosHelperHandlers;

impl HelperHandlers for MacosHelperHandlers {
    fn open_utun(&self, spec: UtunSpec) -> io::Result<OpenedUtun> {
        let mut builder = tun_rs::DeviceBuilder::new()
            .ipv4(spec.address, spec.netmask, spec.destination)
            .mtu(spec.mtu);
        if let Some((addr, prefix)) = spec.ipv6 {
            builder = builder.ipv6(addr, prefix);
        }
        if let Some(name) = spec.name {
            builder = builder.name(name);
        }
        let device = builder
            .build_sync()
            .map_err(|err| io::Error::other(format!("create utun device: {err}")))?;
        let name = device
            .name()
            .map_err(|err| io::Error::other(format!("read utun name: {err}")))?;
        let mtu = device
            .mtu()
            .map_err(|err| io::Error::other(format!("read utun mtu: {err}")))?;
        let raw_fd = device.into_raw_fd();
        // SAFETY: `into_raw_fd` transfers exclusive ownership of the open utun fd.
        let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        Ok(OpenedUtun { name, mtu, fd })
    }

    fn apply_routes(&self, add: &[HelperRoute], delete: &[HelperRoute]) -> io::Result<()> {
        let mut applied: Vec<&HelperRoute> = Vec::with_capacity(add.len());
        for route in add {
            if let Err(err) = super::tun::apply_route_raw(
                &route.cidr,
                route.interface.as_deref(),
                route.gateway,
                true,
            ) {
                for prev in applied.into_iter().rev() {
                    let _ = super::tun::apply_route_raw(
                        &prev.cidr,
                        prev.interface.as_deref(),
                        prev.gateway,
                        false,
                    );
                }
                return Err(io::Error::other(format!(
                    "add route {} failed: {err:#}",
                    route.cidr
                )));
            }
            applied.push(route);
        }
        for route in delete {
            super::tun::apply_route_raw(
                &route.cidr,
                route.interface.as_deref(),
                route.gateway,
                false,
            )
            .map_err(|err| {
                io::Error::other(format!("delete route {} failed: {err:#}", route.cidr))
            })?;
        }
        Ok(())
    }

    fn apply_system_proxy(&self, ops: &[HelperProxyOp]) -> io::Result<()> {
        if ops.is_empty() {
            return Ok(());
        }
        let cmds: Vec<Vec<String>> = ops.iter().map(HelperProxyOp::to_networksetup_args).collect();
        let refs: Vec<&[String]> = cmds.iter().map(Vec::as_slice).collect();
        let applied = super::system_proxy::apply_macos_native_batch(&refs)
            .map_err(|err| io::Error::other(format!("SCPreferences proxy batch failed: {err:#}")))?;
        if !applied {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "SCPreferences proxy batch was not applied (helper requires root and SCPreferencesLock)",
            ));
        }
        Ok(())
    }

    fn apply_system_dns(&self, ops: &[HelperDnsOp]) -> io::Result<()> {
        if ops.is_empty() {
            return Ok(());
        }
        let cmds: Vec<Vec<String>> = ops.iter().map(HelperDnsOp::to_networksetup_args).collect();
        let applied = super::system_dns::macos_native::apply_batch(&cmds)
            .map_err(|err| io::Error::other(format!("SCPreferences DNS batch failed: {err:#}")))?;
        if !applied {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "SCPreferences DNS batch was not applied (helper requires root and SCPreferencesLock)",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn parse_args_ignores_unrelated_flags() {
        assert!(parse_args(os(&["--unix-elevated", "/tmp/a"])).is_none());
        assert!(parse_args(os(&[])).is_none());
    }

    #[test]
    fn parse_args_accepts_default_and_explicit_socket() {
        assert!(parse_args(os(&["--macos-helper-daemon"]))
            .unwrap()
            .is_ok());
        let custom = parse_args(os(&["--macos-helper-daemon", "--socket", "/tmp/h.sock"]))
            .unwrap()
            .unwrap();
        assert_eq!(custom, PathBuf::from("/tmp/h.sock"));
    }

    #[test]
    fn parse_args_rejects_malformed_flags() {
        assert!(parse_args(os(&["--macos-helper-daemon", "--socket"]))
            .unwrap()
            .is_err());
        assert!(parse_args(os(&["--macos-helper-daemon", "--extra"]))
            .unwrap()
            .is_err());
    }
}
