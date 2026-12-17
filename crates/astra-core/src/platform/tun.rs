use crate::{mode_config::Tun, runtime::Current};
use anyhow::{ensure, Context, Result};
use astra_model::{config::proxy::EgressConfig, Inbound};
use futures_util::{SinkExt, StreamExt};
#[cfg(not(windows))]
use std::process::Command;
use std::sync::Arc;
use tokio::{sync::mpsc, task::JoinSet};

#[cfg(target_os = "macos")]
type MacosHelperSession = Arc<std::sync::Mutex<astra_platform::macos_helper::HelperClient>>;

pub struct Prepared {
    #[cfg(windows)]
    adapter: Option<Arc<super::windows_network::AdapterGuard>>,
    #[cfg(target_os = "macos")]
    helper_session: Option<MacosHelperSession>,
    device: Arc<tun_rs::AsyncDevice>,
    config: Tun,
    egress: EgressConfig,
    routes: Routes,
}
pub struct Guard {
    task: Option<astra_platform::supervision::Task>,
    #[cfg(windows)]
    adapter: Option<Arc<super::windows_network::AdapterGuard>>,
    _device: Arc<tun_rs::AsyncDevice>,
    routes: Routes,
    #[cfg(target_os = "macos")]
    helper_session: Option<MacosHelperSession>,
    config: Tun,
}
impl Guard {
    pub(crate) fn name(&self) -> Result<String> {
        Ok(self._device.name()?)
    }
    pub async fn failure(&mut self) -> Option<String> {
        match self.task.as_mut() {
            Some(task) => task.check().await,
            None => None,
        }
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}
#[derive(Default)]
pub(crate) struct Routes {
    owned: Vec<Arc<OwnedRoute>>,
}
#[cfg(not(windows))]
impl Drop for Routes {
    fn drop(&mut self) {
        let owned = std::mem::take(&mut self.owned);
        if owned.len() <= 1 {
            drop(owned);
            return;
        }
        let mut unique = Vec::new();
        let mut shared = Vec::new();
        for arc in owned {
            match Arc::try_unwrap(arc) {
                Ok(route) => unique.push(route),
                Err(arc) => shared.push(arc),
            }
        }
        drop(shared);
        if unique.len() <= 1 {
            drop(unique);
            return;
        }
        std::thread::scope(|s| {
            for route in unique {
                s.spawn(move || drop(route));
            }
        });
    }
}
#[derive(Clone, PartialEq, Eq)]
struct RouteSpec {
    cidr: String,
    interface: Option<String>,
    gateway: Option<std::net::IpAddr>,
}
impl RouteSpec {
    fn parse(
        cidr: &str,
        interface: Option<&str>,
        gateway: Option<std::net::IpAddr>,
    ) -> Result<Self> {
        let network: ipnet::IpNet = cidr.parse()?;
        Ok(Self {
            cidr: network.trunc().to_string(),
            interface: interface.map(str::to_owned),
            gateway,
        })
    }
}
pub(crate) struct OwnedRoute {
    spec: RouteSpec,
    #[cfg(not(windows))]
    record: RouteRecord,
    #[cfg(not(windows))]
    lease: super::network_recovery::Lease,
    #[cfg(target_os = "macos")]
    helper_session: Option<MacosHelperSession>,
    #[cfg(windows)]
    _route: super::windows_network::Route,
}
#[cfg(not(windows))]
impl Drop for OwnedRoute {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(session) = &self.helper_session {
            let helper_route = astra_platform::macos_helper::HelperRoute {
                cidr: self.record.cidr.clone(),
                interface: self.record.interface.clone(),
                gateway: self.record.gateway,
            };
            let result = session
                .lock()
                .map_err(|_| anyhow::anyhow!("macos helper session lock poisoned"))
                .and_then(|mut client| {
                    client
                        .apply_routes(Vec::new(), vec![helper_route])
                        .map_err(anyhow::Error::from)
                });
            match result {
                Ok(()) => {
                    if let Err(error) = self.lease.complete() {
                        tracing::error!(%error, "route restoration checkpoint failed");
                    }
                    return;
                }
                Err(error) => {
                    tracing::debug!(%error, "macos helper route delete failed; falling back to local recovery");
                }
            }
        }
        match recover_route(&self.record, true) {
            Ok(()) => {
                if let Err(error) = self.lease.complete() {
                    tracing::error!(%error, "route restoration checkpoint failed");
                }
            }
            Err(error) => {
                self.lease.failed(&error);
                tracing::error!(%error, "owned TUN route recovery remains pending");
            }
        }
    }
}
#[cfg(not(windows))]
pub(crate) fn apply_route_raw(
    cidr: &str,
    interface: Option<&str>,
    gateway: Option<std::net::IpAddr>,
    add: bool,
) -> Result<()> {
    command(&route(cidr, interface, gateway, add))
}
#[cfg(not(windows))]
fn command(args: &[String]) -> Result<()> {
    let output = astra_platform::command::output(Command::new(&args[0]).args(&args[1..]))?;
    ensure!(
        output.status.success(),
        "route command failed: {}{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    Ok(())
}
#[cfg(not(windows))]
fn route(
    cidr: &str,
    interface: Option<&str>,
    gateway: Option<std::net::IpAddr>,
    add: bool,
) -> Vec<String> {
    let ipv6 = cidr.contains(':');
    let mut args: Vec<String> = if cfg!(target_os = "macos") {
        vec![
            "/sbin/route".into(),
            "-n".into(),
            if add { "add" } else { "delete" }.into(),
            if ipv6 { "-inet6" } else { "-inet" }.into(),
            "-net".into(),
            cidr.into(),
        ]
    } else {
        vec![
            "ip".into(),
            if ipv6 { "-6" } else { "-4" }.into(),
            "route".into(),
            if add { "add" } else { "del" }.into(),
            cidr.into(),
        ]
    };
    if let Some(gateway) = gateway {
        if !cfg!(target_os = "macos") {
            args.push("via".into());
        }
        args.push(gateway.to_string());
    }
    // macOS -interface marks an on-link route; it must not be combined with a
    // gateway route. The existing connected route determines gateway egress.
    if let Some(interface) = interface.filter(|_| !cfg!(target_os = "macos") || gateway.is_none()) {
        args.push(
            if cfg!(target_os = "macos") {
                "-interface"
            } else {
                "dev"
            }
            .into(),
        );
        args.push(interface.into());
    }
    args
}
#[cfg(not(windows))]
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct RouteRecord {
    cidr: String,
    interface: Option<String>,
    gateway: Option<std::net::IpAddr>,
    fingerprint: Option<String>,
}
#[cfg(not(windows))]
fn route_fingerprint(record: &RouteRecord) -> Result<Option<String>> {
    let network: ipnet::IpNet = record.cidr.parse()?;
    if cfg!(target_os = "linux") {
        let output = astra_platform::command::output(Command::new("ip").args([
            if network.addr().is_ipv4() { "-4" } else { "-6" },
            "-j",
            "route",
            "show",
            "exact",
            &record.cidr,
        ]))?;
        ensure!(
            output.status.success(),
            "failed to inspect route: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let rows: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout)?;
        if rows.is_empty() {
            return Ok(None);
        }
        ensure!(rows.len() == 1, "route ownership is ambiguous");
        let mut stable = serde_json::Map::new();
        for key in [
            "dst", "gateway", "dev", "protocol", "scope", "type", "metric", "prefsrc", "table",
        ] {
            if let Some(value) = rows[0].get(key) {
                stable.insert(key.to_owned(), value.clone());
            }
        }
        return Ok(Some(serde_json::to_string(&stable)?));
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(fingerprint) = astra_platform::macos_routes::route_get_fingerprint(
            network.network(),
            network.prefix_len(),
        ) {
            return Ok(fingerprint);
        }
    }
    let output = astra_platform::command::output(Command::new("/sbin/route").args([
        "-n",
        "get",
        if network.addr().is_ipv4() {
            "-inet"
        } else {
            "-inet6"
        },
        "-net",
        &record.cidr,
    ]))?;
    ensure!(
        output.status.success(),
        "failed to inspect route: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout)?;
    let fields: std::collections::BTreeMap<_, _> = text
        .lines()
        .filter_map(|l| l.trim().split_once(':'))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect();
    let expected = network.network().to_string();
    let dest_matches = fields.get("destination").is_some_and(|v| {
        v == &expected
            || v == &record.cidr
            || (network.addr().is_ipv4() && network.prefix_len() == 0 && v == "default")
    });
    let expected_mask = network.netmask().to_string();
    let mask_matches = if network.prefix_len() == network.max_prefix_len() {
        fields.get("mask").is_none_or(|v| v == &expected_mask)
    } else if network.prefix_len() == 0 {
        fields
            .get("mask")
            .is_some_and(|v| v == "default" || v == &expected_mask)
    } else {
        fields.get("mask").is_some_and(|v| v == &expected_mask)
    };
    if !dest_matches || !mask_matches {
        return Ok(None);
    }
    let mut stable = std::collections::BTreeMap::new();
    for key in ["destination", "mask", "gateway", "interface", "flags"] {
        if let Some(v) = fields.get(key) {
            stable.insert(key, v);
        }
    }
    Ok(Some(serde_json::to_string(&stable)?))
}
#[cfg(not(windows))]
pub(super) fn recover_route(record: &RouteRecord, committed: bool) -> Result<()> {
    let Some(actual) = route_fingerprint(record)? else {
        return Ok(());
    };
    ensure!(
        committed && record.fingerprint.as_ref() == Some(&actual),
        "route ownership is unknown or changed externally; preserving it"
    );
    command(&route(
        &record.cidr,
        record.interface.as_deref(),
        record.gateway,
        false,
    ))
}
fn create_owned_route(
    spec: RouteSpec,
    #[cfg(target_os = "macos")] helper_session: Option<MacosHelperSession>,
) -> Result<OwnedRoute> {
    #[cfg(windows)]
    {
        let interface = spec
            .interface
            .as_deref()
            .context("Windows route requires an interface")?;
        Ok(OwnedRoute {
            _route: super::windows_network::Route::create(&spec.cidr, interface, spec.gateway)?,
            spec,
        })
    }
    #[cfg(not(windows))]
    {
        let mut record = RouteRecord {
            cidr: spec.cidr.clone(),
            interface: spec.interface.clone(),
            gateway: spec.gateway,
            fingerprint: None,
        };
        ensure!(
            route_fingerprint(&record)?.is_none(),
            "route already exists; refusing to replace it"
        );
        let lease = super::network_recovery::Lease::prepare(
            super::network_recovery::Resource::UnixRoute(record.clone()),
        )?;
        #[cfg(target_os = "macos")]
        let used_helper = if let Some(session) = &helper_session {
            let helper_route = astra_platform::macos_helper::HelperRoute {
                cidr: spec.cidr.clone(),
                interface: spec.interface.clone(),
                gateway: spec.gateway,
            };
            session
                .lock()
                .map_err(|_| anyhow::anyhow!("macos helper session lock poisoned"))?
                .apply_routes(vec![helper_route], Vec::new())
                .context("macos helper add route failed")?;
            true
        } else {
            false
        };
        #[cfg(not(target_os = "macos"))]
        let used_helper = false;
        if !used_helper {
            command(&route(
                &spec.cidr,
                spec.interface.as_deref(),
                spec.gateway,
                true,
            ))?;
        }
        record.fingerprint = route_fingerprint(&record)?;
        ensure!(
            record.fingerprint.is_some(),
            "created route could not be verified; recovery record retained"
        );
        let owned = OwnedRoute {
            record,
            lease,
            #[cfg(target_os = "macos")]
            helper_session,
            spec,
        };
        owned
            .lease
            .commit_resource(super::network_recovery::Resource::UnixRoute(
                owned.record.clone(),
            ))?;
        Ok(owned)
    }
}

impl Routes {
    /// Best-effort installation of routes into `interface` (the TUN) outside the
    /// TUN generation, e.g. system DNS takeover routes; refuses to replace
    /// existing routes. Distinct CIDRs are installed in parallel on Unix and any
    /// successfully owned routes are retained for rollback on drop.
    pub(crate) fn add_into_all(
        &mut self,
        cidrs: &[String],
        interface: &str,
    ) -> Vec<(String, anyhow::Error)> {
        let mut failures = Vec::new();
        let mut parallel = Vec::new();
        let mut trailing = Vec::new();
        let mut seen_cidrs = std::collections::HashSet::new();
        for cidr in cidrs {
            match RouteSpec::parse(cidr, Some(interface), None) {
                Ok(spec) => {
                    if seen_cidrs.insert(spec.cidr.clone()) {
                        parallel.push((cidr.clone(), spec));
                    } else {
                        trailing.push((cidr.clone(), spec));
                    }
                }
                Err(error) => failures.push((cidr.clone(), error)),
            }
        }
        #[cfg(target_os = "macos")]
        let helper_session: Option<MacosHelperSession> =
            if unsafe { libc::geteuid() != 0 } && astra_platform::macos_helper::is_available() {
                astra_platform::macos_helper::HelperClient::connect()
                    .ok()
                    .map(|client| Arc::new(std::sync::Mutex::new(client)))
            } else {
                None
            };
        #[cfg(not(windows))]
        if parallel.len() > 1 {
            let results: Vec<(String, Result<OwnedRoute>)> = std::thread::scope(|s| {
                let handles: Vec<_> = parallel
                    .into_iter()
                    .map(|(cidr, spec)| {
                        #[cfg(target_os = "macos")]
                        let session = helper_session.clone();
                        (
                            cidr,
                            s.spawn(move || {
                                create_owned_route(
                                    spec,
                                    #[cfg(target_os = "macos")]
                                    session,
                                )
                            }),
                        )
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|(cidr, handle)| {
                        let result = handle
                            .join()
                            .unwrap_or_else(|_| Err(anyhow::anyhow!("route setup worker panicked")));
                        (cidr, result)
                    })
                    .collect()
            });
            for (cidr, result) in results {
                match result {
                    Ok(owned) => self.owned.push(Arc::new(owned)),
                    Err(error) => failures.push((cidr, error)),
                }
            }
        } else {
            for (cidr, spec) in parallel {
                match create_owned_route(
                    spec,
                    #[cfg(target_os = "macos")]
                    helper_session.clone(),
                ) {
                    Ok(owned) => self.owned.push(Arc::new(owned)),
                    Err(error) => failures.push((cidr, error)),
                }
            }
        }
        #[cfg(windows)]
        for (cidr, spec) in parallel {
            match create_owned_route(spec) {
                Ok(owned) => self.owned.push(Arc::new(owned)),
                Err(error) => failures.push((cidr, error)),
            }
        }
        for (cidr, spec) in trailing {
            match create_owned_route(
                spec,
                #[cfg(target_os = "macos")]
                helper_session.clone(),
            ) {
                Ok(owned) => self.owned.push(Arc::new(owned)),
                Err(error) => failures.push((cidr, error)),
            }
        }
        failures
    }
    fn add_all(
        &mut self,
        specs: Vec<RouteSpec>,
        previous_owned: &[Arc<OwnedRoute>],
        #[cfg(target_os = "macos")] helper_session: Option<MacosHelperSession>,
    ) -> Result<()> {
        let mut slots: Vec<Option<Arc<OwnedRoute>>> = vec![None; specs.len()];
        let mut parallel = Vec::new();
        let mut trailing = Vec::new();
        let mut seen_cidrs = std::collections::HashSet::new();
        for (index, spec) in specs.into_iter().enumerate() {
            if let Some(existing) = previous_owned.iter().find(|owned| owned.spec == spec) {
                slots[index] = Some(existing.clone());
            } else if seen_cidrs.insert(spec.cidr.clone()) {
                parallel.push((index, spec));
            } else {
                trailing.push((index, spec));
            }
        }
        #[cfg(not(windows))]
        let mut first_error = if parallel.len() <= 1 {
            let mut error = None;
            for (index, spec) in parallel {
                match create_owned_route(
                    spec,
                    #[cfg(target_os = "macos")]
                    helper_session.clone(),
                ) {
                    Ok(owned) => slots[index] = Some(Arc::new(owned)),
                    Err(err) => {
                        error = Some(err);
                        break;
                    }
                }
            }
            error
        } else {
            let results: Vec<(usize, Result<OwnedRoute>)> = std::thread::scope(|s| {
                let handles: Vec<_> = parallel
                    .into_iter()
                    .map(|(index, spec)| {
                        #[cfg(target_os = "macos")]
                        let session = helper_session.clone();
                        (
                            index,
                            s.spawn(move || {
                                create_owned_route(
                                    spec,
                                    #[cfg(target_os = "macos")]
                                    session,
                                )
                            }),
                        )
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|(index, handle)| {
                        let result = handle
                            .join()
                            .unwrap_or_else(|_| Err(anyhow::anyhow!("route setup worker panicked")));
                        (index, result)
                    })
                    .collect()
            });
            let mut error = None;
            for (index, result) in results {
                match result {
                    Ok(owned) => slots[index] = Some(Arc::new(owned)),
                    Err(err) => {
                        if error.is_none() {
                            error = Some(err);
                        }
                    }
                }
            }
            error
        };
        #[cfg(windows)]
        let mut first_error = {
            let mut error = None;
            for (index, spec) in parallel {
                match create_owned_route(spec) {
                    Ok(owned) => slots[index] = Some(Arc::new(owned)),
                    Err(err) => {
                        error = Some(err);
                        break;
                    }
                }
            }
            error
        };
        if first_error.is_none() {
            for (index, spec) in trailing {
                match create_owned_route(
                    spec,
                    #[cfg(target_os = "macos")]
                    helper_session.clone(),
                ) {
                    Ok(owned) => slots[index] = Some(Arc::new(owned)),
                    Err(err) => {
                        first_error = Some(err);
                        break;
                    }
                }
            }
        }
        for owned in slots.into_iter().flatten() {
            self.owned.push(owned);
        }
        if let Some(error) = first_error {
            return Err(error);
        }
        Ok(())
    }
}
pub async fn prepare(
    config: Tun,
    egress: EgressConfig,
    previous: Option<&Guard>,
) -> Result<Prepared> {
    #[cfg(windows)]
    ensure!(astra_platform::elevation::is_elevated()?,
        "Enabling Windows TUN requires administrator permission; enable it from the updated TUI to request an elevated restart, or run the core as administrator (the profile is unchanged)");
    // Reuse the same native device when its identity/address is unchanged. Routes
    // are reference-counted so a candidate can share existing owned routes safely.
    let existing_device = previous
        .filter(|guard| {
            guard.config.name == config.name
                && guard.config.address == config.address
                && guard.config.prefix == config.prefix
                && guard.config.ipv6_address == config.ipv6_address
                && guard.config.ipv6_prefix == config.ipv6_prefix
        })
        .map(|guard| guard._device.clone());
    super::network_recovery::ensure()?;
    #[cfg(windows)]
    let old_adapter = previous.and_then(|g| g.adapter.clone());
    #[cfg(target_os = "macos")]
    let old_helper_session = previous.and_then(|g| g.helper_session.clone());
    let device_config = config.clone();
    let device = tokio::task::spawn_blocking(move || {
        if let Some(device) = existing_device {
            #[cfg(windows)]
            return Ok::<_, anyhow::Error>((device, old_adapter));
            #[cfg(target_os = "macos")]
            return Ok::<_, anyhow::Error>((device, old_helper_session));
            #[cfg(all(not(windows), not(target_os = "macos")))]
            return Ok::<_, anyhow::Error>(device);
        }
        #[cfg(target_os = "macos")]
        if unsafe { libc::geteuid() != 0 } && astra_platform::macos_helper::is_available() {
            use std::os::fd::IntoRawFd;
            let mask_u32 = if device_config.prefix == 0 {
                0u32
            } else if device_config.prefix >= 32 {
                u32::MAX
            } else {
                u32::MAX << (32 - device_config.prefix)
            };
            let mut client = astra_platform::macos_helper::HelperClient::connect()
                .context("connect to macOS privileged helper for utun")?;
            let opened = client
                .open_utun(astra_platform::macos_helper::UtunSpec {
                    name: device_config.name.clone(),
                    address: device_config.address,
                    netmask: std::net::Ipv4Addr::from(mask_u32),
                    destination: None,
                    ipv6: device_config
                        .ipv6_address
                        .map(|addr| (addr, device_config.ipv6_prefix)),
                    mtu: device_config.mtu,
                })
                .context("request utun from macOS privileged helper")?;
            let raw_fd = opened.fd.into_raw_fd();
            // SAFETY: `raw_fd` is an exclusively-owned, valid utun descriptor received via SCM_RIGHTS.
            let device = unsafe { tun_rs::AsyncDevice::from_fd(raw_fd) }
                .context("wrap macOS helper utun descriptor into AsyncDevice")?;
            tracing::info!(name = %opened.name, mtu = opened.mtu, "opened utun via macOS privileged helper");
            return Ok((
                Arc::new(device),
                Some(Arc::new(std::sync::Mutex::new(client))),
            ));
        }
        #[cfg(not(windows))]
        let mut builder = tun_rs::DeviceBuilder::new()
            .ipv4(device_config.address, device_config.prefix, None)
            .mtu(device_config.mtu);
        #[cfg(not(windows))]
        if let Some(address) = device_config.ipv6_address {
            builder = builder.ipv6(address, device_config.ipv6_prefix);
        }
        #[cfg(windows)]
        {
            let library = std::env::var_os("ASTRA_WINTUN_DLL").map(std::path::PathBuf::from)
                .unwrap_or(std::env::current_exe()?.with_file_name("wintun.dll"));
            let library = std::fs::canonicalize(library).context("Windows TUN requires a trusted, matching-architecture wintun.dll beside astra-core.exe, or ASTRA_WINTUN_DLL")?;
            // Acquire the Wintun session before changing any adapter settings.
            // tun-rs opens a matching named Wintun adapter, or creates a new one.
            let mut builder = tun_rs::DeviceBuilder::new()
                .wintun_file(library.to_str().context("Wintun DLL path must be UTF-8")?.to_owned())
                .delete_driver(false);
            if let Some(name) = &device_config.name {
                builder = builder.name(name);
            }
            let existing = device_config.name.as_deref().is_some_and(|name|
                super::windows_network::interface_index(name).is_ok());
            let device = builder.build_async().with_context(|| {
                if existing {
                    format!("open existing Windows TUN {:?}; the adapter must be Wintun and available for a new session", device_config.name.as_deref().unwrap_or_default())
                } else {
                    "create Windows TUN device (requires administrator and Wintun)".to_owned()
                }
            })?;
            let adapter = if existing { Some(Arc::new(super::windows_network::AdapterGuard::prepare(device.if_index()?, &device_config)?)) } else { None };
            device.set_mtu(device_config.mtu).context("configure Windows TUN MTU")?;
            device.set_metric(5).context("configure Windows TUN metric")?;
            device.set_network_address(device_config.address, device_config.prefix, None)
                .context("configure Windows TUN IPv4 address")?;
            if let Some(address) = device_config.ipv6_address {
                device.add_address_v6(address, device_config.ipv6_prefix)
                    .context("configure Windows TUN IPv6 address")?;
            }
            tracing::info!(name = %device.name()?, reused = existing, "Windows TUN session opened");
            if let Some(adapter) = &adapter { adapter.commit()?; }
            Ok((Arc::new(device), adapter))
        }
        #[cfg(target_os = "macos")]
        {
            if let Some(name) = &device_config.name {
                builder = builder.name(name);
            }
            Ok((
                Arc::new(builder.build_async().context(
                    "create native TUN device (Unix requires root/CAP_NET_ADMIN)",
                )?),
                None,
            ))
        }
        #[cfg(all(not(windows), not(target_os = "macos")))]
        {
            if let Some(name) = &device_config.name {
                builder = builder.name(name);
            }
            Ok(Arc::new(builder.build_async().context(
                "create native TUN device (Unix requires root/CAP_NET_ADMIN)",
            )?))
        }
    })
    .await??;
    #[cfg(windows)]
    let (device, adapter) = device;
    #[cfg(target_os = "macos")]
    let (device, helper_session) = device;
    let name = device.name()?;
    #[cfg(windows)]
    if let Some(interface) = egress.effective_interface(true) {
        ensure!(
            super::windows_network::interface_index(interface)? != device.if_index()?,
            "egress.interface must be the original physical egress, not the TUN adapter"
        );
    }
    let mut specs = Vec::with_capacity(config.bypass.len() + config.routes.len());
    for cidr in &config.bypass {
        specs.push(RouteSpec::parse(
            cidr,
            egress.effective_interface(true),
            egress.gateway_for(cidr),
        )?);
    }
    for cidr in &config.routes {
        specs.push(RouteSpec::parse(cidr, Some(&name), None)?);
    }
    let previous_owned: Vec<Arc<OwnedRoute>> = previous
        .map(|guard| guard.routes.owned.clone())
        .unwrap_or_default();
    #[cfg(target_os = "macos")]
    let route_helper_session = helper_session.clone();
    let routes = tokio::task::spawn_blocking(move || {
        let mut routes = Routes::default();
        routes.add_all(
            specs,
            &previous_owned,
            #[cfg(target_os = "macos")]
            route_helper_session,
        )?;
        Ok::<_, anyhow::Error>(routes)
    })
    .await??;
    ensure!(
        device.mtu()? == config.mtu,
        "changing TUN MTU requires a new interface name (other settings and nodes can hot reload)"
    );
    tracing::info!(%name, "native TUN device prepared");
    Ok(Prepared {
        device,
        config,
        egress,
        routes,
        #[cfg(target_os = "macos")]
        helper_session,
        #[cfg(windows)]
        adapter,
    })
}
impl Prepared {
    pub(crate) fn bypass_leases(&self) -> Vec<Arc<OwnedRoute>> {
        self.routes
            .owned
            .iter()
            .filter(|owned| {
                self.config.bypass.iter().any(|cidr| {
                    cidr.parse::<ipnet::IpNet>().is_ok_and(|net| {
                        owned.spec
                            == RouteSpec {
                                cidr: net.trunc().to_string(),
                                interface: self
                                    .egress
                                    .effective_interface(true)
                                    .map(str::to_owned),
                                gateway: self.egress.gateway_for(cidr),
                            }
                    })
                })
            })
            .cloned()
            .collect()
    }
    pub fn start(self, current: Current, mut previous: Option<Guard>) -> Guard {
        if let Some(old) = previous
            .as_mut()
            .filter(|old| Arc::ptr_eq(&old._device, &self.device))
        {
            return Guard {
                task: old.task.take(),
                _device: self.device,
                routes: self.routes,
                #[cfg(target_os = "macos")]
                helper_session: self.helper_session,
                config: self.config,
                #[cfg(windows)]
                adapter: self.adapter,
            };
        }
        let device = self.device.clone();
        let config = self.config.clone();
        let task = astra_platform::supervision::Task::spawn_result(
            "TUN packet processing",
            run(device, self.config.mtu, current),
        );
        Guard {
            task: Some(task),
            _device: self.device,
            routes: self.routes,
            #[cfg(target_os = "macos")]
            helper_session: self.helper_session,
            config,
            #[cfg(windows)]
            adapter: self.adapter,
        }
    }
}
async fn run(device: Arc<tun_rs::AsyncDevice>, mtu: u16, current: Current) -> Result<()> {
    netstack_smoltcp::observe_staging(|event| {
        use netstack_smoltcp::StagingEvent;
        let bytes = astra_model::observe::gauge!("buffer.tun.bytes", "TUN 暂存缓冲已分配", "bytes");
        match event {
            StagingEvent::Allocated(n) => bytes.add(n as u64),
            StagingEvent::Released(n) => bytes.subtract(n as u64),
            StagingEvent::Grown(n) => {
                bytes.add(n as u64);
                astra_model::observe::counter!("buffer.tun.grows", "TUN 暂存缓冲扩容次数").add(1);
            }
            StagingEvent::Shrunk(n) => {
                bytes.subtract(n as u64);
                astra_model::observe::counter!("buffer.tun.shrinks", "TUN 暂存缓冲收缩次数").add(1);
            }
        }
    });
    let (stack, runner, udp, tcp) = netstack_smoltcp::StackBuilder::default()
        .enable_tcp(true)
        .enable_udp(true)
        .enable_icmp(true)
        .stack_buffer_size(256)
        .tcp_buffer_size(256)
        .udp_buffer_size(256)
        // Two 256 KiB windows plus two adaptive 4..64 KiB staging buffers:
        // cap TCP buffers at 160 MiB, including SYNs awaiting dispatch.
        .tcp_socket_limit(256)
        .tcp_recv_buffer_size(256 * 1024)
        .tcp_send_buffer_size(256 * 1024)
        .tcp_staging_buffer_size(64 * 1024)
        .mtu(mtu as usize)
        .build()?;
    let (mut sink, mut packets) = stack.split();
    let mut jobs = JoinSet::new();
    if let Some(runner) = runner {
        jobs.spawn(async move {
            runner.await?;
            Ok(())
        });
    }
    let reader_device = device.clone();
    let reader_current = current.clone();
    let (raw_send, mut raw_receive) = mpsc::channel::<Vec<u8>>(256);
    jobs.spawn(async move {
        let mut packet = vec![0; 65536];
        let mut fragments = super::tun_fragments::Reassembly::default();
        let mut warned_scope = false;
        let mut self_exclusion = super::tun_ingress::SelfExclusion::default();
        loop {
            let count = reader_device.recv(&mut packet).await?;
            // Consult the active generation: same-device reload keeps this reader.
            let app = reader_current.load();
            let has_egress_interface = app
                .config
                .tun
                .is_some()
                && app.config.egress.effective_interface(true).is_some();
            if !super::tun_ingress::accepts(&packet[..count], has_egress_interface) {
                if !warned_scope {
                    tracing::warn!("TUN dropped invalid or unscoped IPv6 link-local traffic; configure egress.interface with the physical egress to forward link-local traffic safely");
                    warned_scope = true;
                }
                continue;
            }
            let Some(packet) = fragments.accept(&packet[..count]) else { continue; };
            if self_exclusion.excludes(&packet).await {
                tracing::debug!(target: "astra_route", phase = "self_excluded", "TUN excluded a proxy-core packet before stack allocation");
                continue;
            }
            sink.send(packet.into_owned()).await?;
        }
        #[allow(unreachable_code)]
        Ok::<_, anyhow::Error>(())
    });
    jobs.spawn(async move {
        let mut identification = uuid::Uuid::new_v4().as_u128() as u32;
        loop {
            // UDP replies are already complete host-bound IP packets. Writing
            // them back into the stack treats them as new inbound requests.
            let (packet, is_raw_udp) = tokio::select! {
                packet = packets.next() => (packet.context("TUN output closed")??, false),
                Some(packet) = raw_receive.recv() => (packet, true),
            };
            if is_raw_udp && packet.len() > usize::from(mtu) {
                identification = identification.wrapping_add(1);
                for fragment in super::tun_fragments::split(&packet, mtu, identification)? {
                    ensure!(
                        device.send(&fragment).await? == fragment.len(),
                        "partial TUN fragment write"
                    );
                }
                continue;
            }
            let len = packet.len();
            match device.send(&packet).await {
                Ok(sent) => ensure!(sent == len, "partial TUN write"),
                Err(error) if is_raw_udp && is_transient_udp_send_error(&error, len, mtu) => {
                    tracing::debug!(%error, len, mtu, "dropping oversized TUN UDP reply");
                }
                Err(error) => return Err(error.into()),
            }
        }
        #[allow(unreachable_code)]
        Ok::<_, anyhow::Error>(())
    });
    jobs.spawn(tcp_dispatch(
        tcp.context("TCP stack disabled")?,
        current.clone(),
    ));
    jobs.spawn(udp_dispatch(
        udp.context("UDP stack disabled")?,
        raw_send,
        current,
    ));
    // Dropping JoinSet cancels the stack, dispatchers and their bounded workers.
    jobs.join_next().await.context("TUN stack exited")???;
    anyhow::bail!("TUN stack task exited unexpectedly")
}
async fn tcp_dispatch(mut listener: netstack_smoltcp::TcpListener, current: Current) -> Result<()> {
    let mut streams = JoinSet::new();
    loop {
        tokio::select! {
            Some(_) = streams.join_next(), if !streams.is_empty() => {}
            item = listener.next() => {
                let Some((stream, source, destination)) = item else { break; };
                let app = current.load_full();
                // Avoid unbounded tasks waiting for permits under SYN floods.
                let Ok(permit) = app.permits.clone().try_acquire_owned() else { continue; };
                streams.spawn(async move {
                    let _permit = permit;
                    let cancellation = app.egress_signal.clone();
                    let session = async move {
                        if app.intercept_dns(destination) {
                            return crate::dns::tcp(stream, app).await;
                        }
                        crate::inbound::transparent_stream(stream, app, Inbound::Tun, source, destination).await
                    };
                    let result:Result<()>=tokio::select! {
                        _=cancellation.cancelled()=>Err(anyhow::anyhow!("physical egress changed; reconnect TUN session")),
                        result=session=>result,
                    };
                    if let Err(error) = result { tracing::debug!(%error, %source, %destination, "TUN TCP ended"); }
                });
            }
        }
    }
    Ok(())
}
async fn udp_dispatch(
    socket: netstack_smoltcp::UdpSocket,
    raw: mpsc::Sender<Vec<u8>>,
    current: Current,
) -> Result<()> {
    let (mut read, _write) = socket.split();
    let (input, receive) = mpsc::channel(256);
    let (output, mut replies) = mpsc::channel(256);
    let mut workers = JoinSet::new();
    workers.spawn(crate::packet::dispatch(
        receive,
        output,
        current,
        Inbound::Tun,
    ));
    let receive = async {
        while let Some(message) = read.next().await {
            let _ = input.try_send(message);
        }
        Ok::<_, anyhow::Error>(())
    };
    let send = async {
        while let Some((body, source, destination)) = replies.recv().await {
            let packet = match udp_packet(&body, source, destination) {
                Ok(packet) => packet,
                Err(error) => {
                    tracing::debug!(%error, len = body.len(), "dropping unencodable TUN UDP reply");
                    continue;
                }
            };
            if raw.send(packet).await.is_err() {
                break;
            }
        }
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(receive, send)?;
    Ok(())
}
fn is_transient_udp_send_error(error: &std::io::Error, packet_len: usize, mtu: u16) -> bool {
    packet_len > mtu as usize
        || packet_len > 1500
        || matches!(error.raw_os_error(), Some(40 | 90 | 10040))
}
fn udp_packet(
    body: &[u8],
    source: std::net::SocketAddr,
    destination: std::net::SocketAddr,
) -> Result<Vec<u8>> {
    use std::net::IpAddr;
    let builder = match (source.ip().to_canonical(), destination.ip().to_canonical()) {
        (IpAddr::V4(src), IpAddr::V4(dst)) => {
            etherparse::PacketBuilder::ipv4(src.octets(), dst.octets(), 64)
                .udp(source.port(), destination.port())
        }
        (IpAddr::V6(src), IpAddr::V6(dst)) => {
            etherparse::PacketBuilder::ipv6(src.octets(), dst.octets(), 64)
                .udp(source.port(), destination.port())
        }
        _ => anyhow::bail!("UDP source/destination IP family mismatch"),
    };
    let mut packet = Vec::with_capacity(builder.size(body.len()));
    builder.write(&mut packet, body)?;
    Ok(packet)
}

#[cfg(test)]
#[path = "../test/platform_tun_test.rs"]
mod tests;
