//! Local network adapters with friendly names, connection state, IPs and default-route metadata.
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdapterKind {
    Physical,
    Virtual,
    Vpn,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterInfo {
    pub id: String,
    pub friendly_name: Option<String>,
    pub kind: AdapterKind,
    pub connected: bool,
    pub is_default: bool,
    pub ipv4: Vec<Ipv4Addr>,
    pub ipv6: Vec<Ipv6Addr>,
    pub gateway4: Option<Ipv4Addr>,
    pub gateway6: Option<Ipv6Addr>,
}

impl AdapterInfo {
    pub fn short_label(&self) -> String {
        match &self.friendly_name {
            Some(name) if !name.is_empty() && name != &self.id => {
                format!("{name} ({})", self.id)
            }
            _ => self.id.clone(),
        }
    }

    pub fn display_label(&self, zh: bool) -> String {
        let mut details = Vec::new();
        details.push(if self.connected {
            if zh { "已连接" } else { "connected" }
        } else if zh {
            "未连接"
        } else {
            "disconnected"
        });
        if self.is_default {
            details.push(if zh { "默认出口" } else { "default" });
        }
        if self.kind == AdapterKind::Vpn && self.friendly_name.is_none() {
            details.push(if zh { "VPN/隧道" } else { "VPN/tunnel" });
        }
        let ip_note = self
            .ipv4
            .first()
            .map(ToString::to_string)
            .or_else(|| self.ipv6.first().map(ToString::to_string));
        if let Some(ip) = &ip_note {
            details.push(ip.as_str());
        }
        let title = self.short_label();
        format!("{title} · {}", details.join(" · "))
    }
}

/// Filtered adapter metadata sorted by utility: default first, then connected, physical/VPN/virtual.
pub fn adapters(exclude: Option<&str>) -> io::Result<Vec<AdapterInfo>> {
    platform_adapters(exclude)
}

/// Filtered local interface IDs sorted alphabetically for deterministic diagnostics lists.
pub fn names(exclude: Option<&str>) -> io::Result<Vec<String>> {
    finish(
        platform_adapters(exclude)?
            .into_iter()
            .map(|a| a.id)
            .collect(),
        exclude,
    )
}

/// Operational adapters only, without internal/filter pseudo-interfaces: egress choices for probes.
pub fn connected() -> io::Result<Vec<String>> {
    finish(
        platform_adapters(None)?
            .into_iter()
            .filter(|a| a.connected)
            .map(|a| a.id)
            .collect(),
        None,
    )
}

fn finish(mut names: Vec<String>, exclude: Option<&str>) -> io::Result<Vec<String>> {
    names.retain(|name| !name.is_empty() && exclude != Some(name.as_str()));
    names.sort();
    names.dedup();
    Ok(names)
}

fn sort_adapters(items: &mut [AdapterInfo]) {
    let kind_rank = |k: AdapterKind| match k {
        AdapterKind::Physical => 0u8,
        AdapterKind::Vpn => 1,
        AdapterKind::Virtual => 2,
    };
    items.sort_by(|a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then_with(|| b.connected.cmp(&a.connected))
            .then_with(|| kind_rank(a.kind).cmp(&kind_rank(b.kind)))
            .then_with(|| a.id.cmp(&b.id))
    });
}

#[cfg(unix)]
fn is_noise_interface(name: &str) -> bool {
    if name == "lo" || name == "lo0" {
        return true;
    }
    #[cfg(target_os = "macos")]
    {
        for prefix in [
            "gif", "stf", "awdl", "llw", "anpi", "pktap", "ap", "nan", "xhc", "ipsec", "pflog",
            "pfsync", "vmenet",
        ] {
            if let Some(rest) = name.strip_prefix(prefix) {
                if rest.chars().all(|c| c.is_ascii_digit()) {
                    return true;
                }
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        for prefix in ["veth", "docker", "virbr", "br-", "cni", "flannel"] {
            if name.starts_with(prefix) {
                return true;
            }
        }
    }
    false
}

#[cfg(unix)]
fn is_vpn_interface(name: &str) -> bool {
    name.starts_with("utun")
        || name.starts_with("tun")
        || name.starts_with("tap")
        || name.starts_with("ppp")
        || name.starts_with("wg")
        || name.starts_with("tailscale")
}

#[cfg(unix)]
fn is_bridge_interface(name: &str) -> bool {
    name.starts_with("bridge")
}

#[cfg(unix)]
#[derive(Default)]
struct RawIfState {
    up: bool,
    running: bool,
    loopback: bool,
    ipv4: Vec<Ipv4Addr>,
    ipv6: Vec<Ipv6Addr>,
}

#[cfg(unix)]
fn collect_unix_ifaddrs() -> io::Result<BTreeMap<String, RawIfState>> {
    let mut ptr: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut ptr) } != 0 {
        return Err(io::Error::last_os_error());
    }
    struct Guard(*mut libc::ifaddrs);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe { libc::freeifaddrs(self.0) };
        }
    }
    let _guard = Guard(ptr);
    let mut map: BTreeMap<String, RawIfState> = BTreeMap::new();
    let mut cur = ptr;
    unsafe {
        while !cur.is_null() {
            let ifa = &*cur;
            if !ifa.ifa_name.is_null() {
                let name = std::ffi::CStr::from_ptr(ifa.ifa_name)
                    .to_string_lossy()
                    .into_owned();
                let entry = map.entry(name).or_default();
                let flags = ifa.ifa_flags as i32;
                if flags & libc::IFF_LOOPBACK != 0 {
                    entry.loopback = true;
                }
                if flags & libc::IFF_UP != 0 {
                    entry.up = true;
                }
                if flags & libc::IFF_RUNNING != 0 {
                    entry.running = true;
                }
                if !ifa.ifa_addr.is_null() {
                    let family = i32::from((*ifa.ifa_addr).sa_family);
                    if family == libc::AF_INET {
                        let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                        let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                        if !ip.is_loopback() && !entry.ipv4.contains(&ip) {
                            entry.ipv4.push(ip);
                        }
                    } else if family == libc::AF_INET6 {
                        let sin6 = &*(ifa.ifa_addr as *const libc::sockaddr_in6);
                        let ip = Ipv6Addr::from(sin6.sin6_addr.s6_addr);
                        let link_local = (ip.segments()[0] & 0xffc0) == 0xfe80;
                        if !ip.is_loopback() && !link_local && !entry.ipv6.contains(&ip) {
                            entry.ipv6.push(ip);
                        }
                    }
                }
            }
            cur = ifa.ifa_next;
        }
    }
    Ok(map)
}

#[cfg(target_os = "macos")]
fn collect_macos_defaults() -> (Option<String>, HashMap<String, Ipv4Addr>, HashMap<String, Ipv6Addr>) {
    if let Ok(routes) = crate::macos_routes::dump_routes() {
        return collect_macos_defaults_from_routes(&routes);
    }
    collect_macos_defaults_netstat()
}

#[cfg(target_os = "macos")]
fn collect_macos_defaults_from_routes(
    routes: &[crate::macos_routes::MacRoute],
) -> (Option<String>, HashMap<String, Ipv4Addr>, HashMap<String, Ipv6Addr>) {
    let mut default_candidates: Vec<(bool, String)> = Vec::new();
    let mut gw4 = HashMap::new();
    let mut gw6 = HashMap::new();

    for ipv6 in [false, true] {
        for route in routes {
            if route.destination.is_ipv6() != ipv6
                || !route.is_default()
                || !route.is_up()
                || route.is_reject_or_blackhole()
                || route.interface.is_empty()
                || route.interface == "lo0"
            {
                continue;
            }
            if !route.interface.starts_with("utun") {
                default_candidates.push((route.is_ifscope(), route.interface.clone()));
            }
            match route.gateway_ip() {
                Some(IpAddr::V4(ip)) if !ipv6 => {
                    gw4.entry(route.interface.clone()).or_insert(ip);
                }
                Some(IpAddr::V6(ip)) if ipv6 => {
                    gw6.entry(route.interface.clone()).or_insert(ip);
                }
                _ => {}
            }
        }
    }
    default_candidates.sort_by_key(|(scoped, _)| *scoped);
    let primary = default_candidates.into_iter().next().map(|(_, iface)| iface);
    (primary, gw4, gw6)
}

#[cfg(target_os = "macos")]
fn collect_macos_defaults_netstat() -> (Option<String>, HashMap<String, Ipv4Addr>, HashMap<String, Ipv6Addr>) {
    let mut default_candidates: Vec<(bool, String)> = Vec::new();
    let mut gw4 = HashMap::new();
    let mut gw6 = HashMap::new();

    if let Ok(out) = crate::command::output(
        std::process::Command::new("/usr/sbin/netstat").args(["-rn", "-f", "inet"]),
    ) {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                let mut fields = line.split_whitespace();
                if fields.next() != Some("default") {
                    continue;
                }
                let Some(gateway) = fields.next() else { continue };
                let Some(flags) = fields.next() else { continue };
                let Some(iface) = fields.next() else { continue };
                if !flags.contains('U') || flags.contains(['R', 'B']) || iface == "lo0" {
                    continue;
                }
                if !iface.starts_with("utun") {
                    default_candidates.push((flags.contains('I'), iface.to_owned()));
                }
                if let Some(Ok(IpAddr::V4(ip))) =
                    gateway.split('%').next().map(str::parse::<IpAddr>)
                {
                    gw4.entry(iface.to_owned()).or_insert(ip);
                }
            }
        }
    }
    if let Ok(out) = crate::command::output(
        std::process::Command::new("/usr/sbin/netstat").args(["-rn", "-f", "inet6"]),
    ) {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                let mut fields = line.split_whitespace();
                if fields.next() != Some("default") {
                    continue;
                }
                let Some(gateway) = fields.next() else { continue };
                let Some(flags) = fields.next() else { continue };
                let Some(iface) = fields.next() else { continue };
                if !flags.contains('U') || flags.contains(['R', 'B']) || iface == "lo0" {
                    continue;
                }
                if !iface.starts_with("utun") {
                    default_candidates.push((flags.contains('I'), iface.to_owned()));
                }
                if let Some(Ok(IpAddr::V6(ip))) =
                    gateway.split('%').next().map(str::parse::<IpAddr>)
                {
                    gw6.entry(iface.to_owned()).or_insert(ip);
                }
            }
        }
    }
    default_candidates.sort_by_key(|(scoped, _)| *scoped);
    let primary = default_candidates.into_iter().next().map(|(_, iface)| iface);
    (primary, gw4, gw6)
}

#[cfg(target_os = "macos")]
fn platform_adapters(exclude: Option<&str>) -> io::Result<Vec<AdapterInfo>> {
    let raw = collect_unix_ifaddrs()?;
    let hardware_ports: HashMap<String, String> =
        crate::egress_os::macos_hardware_ports().into_iter().collect();
    let (primary_default, gw4, gw6) = collect_macos_defaults();
    let mut items = Vec::new();
    for (name, state) in raw {
        if state.loopback || exclude == Some(name.as_str()) || is_noise_interface(&name) {
            continue;
        }
        let has_routable_ip = !state.ipv4.is_empty() || !state.ipv6.is_empty();
        let vpn = is_vpn_interface(&name);
        if vpn && !has_routable_ip {
            // Skip macOS idle system utun0..N sockets without VPN addresses.
            continue;
        }
        let connected = state.up && state.running && has_routable_ip;
        if is_bridge_interface(&name) && !connected {
            continue;
        }
        let friendly_name = hardware_ports.get(&name).cloned();
        let kind = if vpn {
            AdapterKind::Vpn
        } else if friendly_name.is_some() || name.starts_with("en") {
            AdapterKind::Physical
        } else {
            AdapterKind::Virtual
        };
        let is_default = primary_default.as_deref() == Some(name.as_str());
        items.push(AdapterInfo {
            gateway4: gw4.get(&name).copied(),
            gateway6: gw6.get(&name).copied(),
            id: name,
            friendly_name,
            kind,
            connected,
            is_default,
            ipv4: state.ipv4,
            ipv6: state.ipv6,
        });
    }
    sort_adapters(&mut items);
    Ok(items)
}

#[cfg(target_os = "linux")]
fn linux_hardware_backed(link: &std::path::Path, depth: usize) -> bool {
    link.join("device").exists()
        || (depth < 8
            && std::fs::read_dir(link).is_ok_and(|entries| {
                entries.flatten().any(|entry| {
                    entry.file_name().as_encoded_bytes().starts_with(b"lower_")
                        && linux_hardware_backed(&entry.path(), depth + 1)
                })
            }))
}

#[cfg(target_os = "linux")]
fn collect_linux_defaults() -> (Option<String>, HashMap<String, Ipv4Addr>, HashMap<String, Ipv6Addr>) {
    let mut candidates: Vec<(bool, u64, String)> = Vec::new();
    let mut gw4 = HashMap::new();
    let mut gw6 = HashMap::new();
    for family in ["-4", "-6"] {
        let Ok(output) = crate::command::output(
            std::process::Command::new("ip").args(["-j", family, "route", "show", "default"]),
        ) else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        let Ok(rows) = serde_json::from_slice::<Vec<serde_json::Value>>(&output.stdout) else {
            continue;
        };
        for row in rows {
            let Some(dev) = row["dev"].as_str() else { continue };
            if dev == "lo" {
                continue;
            }
            if row["flags"]
                .as_array()
                .is_some_and(|flags| flags.iter().any(|f| f.as_str() == Some("linkdown")))
            {
                continue;
            }
            let metric = row["metric"].as_u64().unwrap_or(0);
            if linux_hardware_backed(&std::path::Path::new("/sys/class/net").join(dev), 0) {
                candidates.push((family == "-6", metric, dev.to_owned()));
            }
            match row["gateway"].as_str().and_then(|s| s.parse::<IpAddr>().ok()) {
                Some(IpAddr::V4(ip)) => {
                    gw4.entry(dev.to_owned()).or_insert(ip);
                }
                Some(IpAddr::V6(ip)) => {
                    gw6.entry(dev.to_owned()).or_insert(ip);
                }
                None => {}
            }
        }
    }
    candidates.sort_by_key(|(v6, metric, _)| (*v6, *metric));
    let primary = candidates.into_iter().next().map(|(_, _, dev)| dev);
    (primary, gw4, gw6)
}

#[cfg(target_os = "linux")]
fn platform_adapters(exclude: Option<&str>) -> io::Result<Vec<AdapterInfo>> {
    let raw = collect_unix_ifaddrs()?;
    let (primary_default, gw4, gw6) = collect_linux_defaults();
    let mut items = Vec::new();
    for (name, state) in raw {
        if state.loopback || exclude == Some(name.as_str()) || is_noise_interface(&name) {
            continue;
        }
        let has_routable_ip = !state.ipv4.is_empty() || !state.ipv6.is_empty();
        let vpn = is_vpn_interface(&name);
        let hardware = linux_hardware_backed(&std::path::Path::new("/sys/class/net").join(&name), 0);
        if vpn && !has_routable_ip {
            continue;
        }
        let connected = state.up && state.running && has_routable_ip;
        let kind = if vpn {
            AdapterKind::Vpn
        } else if hardware {
            AdapterKind::Physical
        } else {
            AdapterKind::Virtual
        };
        let is_default = primary_default.as_deref() == Some(name.as_str());
        items.push(AdapterInfo {
            gateway4: gw4.get(&name).copied(),
            gateway6: gw6.get(&name).copied(),
            id: name,
            friendly_name: None,
            kind,
            connected,
            is_default,
            ipv4: state.ipv4,
            ipv6: state.ipv6,
        });
    }
    sort_adapters(&mut items);
    Ok(items)
}

#[cfg(windows)]
fn utf16_z(slice: &[u16]) -> String {
    let end = slice.iter().position(|c| *c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..end]).trim().to_owned()
}

#[cfg(windows)]
fn platform_adapters(exclude: Option<&str>) -> io::Result<Vec<AdapterInfo>> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        FreeMibTable, GetIfTable2, MIB_IF_TABLE2,
    };
    let mut pointer = std::ptr::null_mut();
    let status = unsafe { GetIfTable2(&mut pointer) };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    struct Table(*mut MIB_IF_TABLE2);
    impl Drop for Table {
        fn drop(&mut self) {
            unsafe { FreeMibTable(self.0.cast()) };
        }
    }
    let table = Table(pointer);
    let rows = unsafe {
        std::slice::from_raw_parts((*table.0).Table.as_ptr(), (*table.0).NumEntries as usize)
    };
    let mut items = Vec::new();
    for row in rows {
        if row.Type == 24 || (row.InterfaceAndOperStatusFlags._bitfield & 0x2 != 0) {
            continue;
        }
        let alias = utf16_z(&row.Alias);
        if alias.is_empty()
            || exclude.is_some_and(|ex| ex == alias || ex == row.InterfaceIndex.to_string())
        {
            continue;
        }
        let desc = utf16_z(&row.Description);
        let friendly_name = (!desc.is_empty() && desc != alias).then_some(desc);
        let hardware = row.InterfaceAndOperStatusFlags._bitfield & 0x1 != 0;
        let kind = if hardware {
            AdapterKind::Physical
        } else if row.Type == 53 || row.Type == 131 {
            AdapterKind::Vpn
        } else {
            AdapterKind::Virtual
        };
        items.push(AdapterInfo {
            id: alias,
            friendly_name,
            kind,
            connected: row.OperStatus == 1,
            is_default: false,
            ipv4: Vec::new(),
            ipv6: Vec::new(),
            gateway4: None,
            gateway6: None,
        });
    }
    sort_adapters(&mut items);
    Ok(items)
}

#[cfg(test)]
#[path = "../test/network_interfaces_test.rs"]
mod tests;
