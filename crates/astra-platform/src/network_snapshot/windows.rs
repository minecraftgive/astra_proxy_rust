#![cfg_attr(not(windows), allow(dead_code))]
//! Read adapter, address and route tables directly with Windows IP Helper.
//! NRPT failure is independent of adapter DNS and is never reported as no policy.
use super::*;
use serde_json::Value;

async fn powershell(script: &str) -> io::Result<Value> {
    let text = command(
        "powershell.exe",
        &[
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            script,
        ],
    )
    .await?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(io::Error::other)
}
fn rows(value: &Value) -> Vec<&Value> {
    match value {
        Value::Array(rows) => rows.iter().collect(),
        Value::Null => vec![],
        _ => vec![value],
    }
}
fn strings(value: &Value) -> Vec<String> {
    rows(value)
        .into_iter()
        .filter_map(Value::as_str)
        .flat_map(|s| s.split([',', ';']).map(str::trim))
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}
#[cfg(windows)]
pub(super) async fn network() -> (Vec<Interface>, Vec<Route>, Vec<Issue>) {
    match tokio::task::spawn_blocking(native_network).await {
        Ok(snapshot) => snapshot,
        Err(error) => (vec![], vec![], vec![issue("interfaces", error)]),
    }
}

#[cfg(windows)]
fn native_network() -> (Vec<Interface>, Vec<Route>, Vec<Issue>) {
    use crate::diagnostic_path::sockaddr_ip;
    use windows_sys::Win32::{
        NetworkManagement::{IpHelper::*, Ndis::IfOperStatusUp},
        Networking::WinSock::AF_UNSPEC,
    };
    struct MibTable(*mut std::ffi::c_void);
    impl Drop for MibTable {
        fn drop(&mut self) {
            // SAFETY: only successful IP Helper allocations acquire this guard.
            unsafe { FreeMibTable(self.0) };
        }
    }
    let mut issues = Vec::new();
    // Windows returns variable-length tables with one trailing array. Keep the
    // allocation alive for the entire loop and copy only owned fields out.
    macro_rules! visit {
        ($name:literal, $api:ident($($arg:expr),*), $row:ident, $body:block) => {{
            let mut ptr = std::ptr::null_mut();
            let status = unsafe { $api($($arg,)* &mut ptr) };
            if status != 0 {
                issues.push(issue($name, io::Error::from_raw_os_error(status as i32)));
            } else if ptr.is_null() {
                issues.push(issue($name, "missing IP Helper table"));
            } else {
                let _table = MibTable(ptr.cast());
                // SAFETY: the API provides NumEntries initialized rows at Table.
                let count = unsafe { (*ptr).NumEntries } as usize;
                let rows = unsafe {
                    std::slice::from_raw_parts((*ptr).Table.as_ptr(), count)
                };
                for $row in rows $body
            }
        }};
    }
    let mut interfaces = Vec::new();
    visit!("interfaces", GetIfTable2(), row, {
        let end = row
            .Alias
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(row.Alias.len());
        let kind = if row.Type == IF_TYPE_SOFTWARE_LOOPBACK {
            InterfaceKind::Loopback
        } else if row.InterfaceAndOperStatusFlags._bitfield & 1 != 0 {
            InterfaceKind::Physical
        } else {
            InterfaceKind::Virtual
        };
        interfaces.push(Interface {
            id: row.InterfaceIndex.to_string(),
            index: row.InterfaceIndex,
            name: String::from_utf16_lossy(&row.Alias[..end]),
            kind,
            connected: row.OperStatus == IfOperStatusUp,
            addresses: Vec::new(),
            source: "Windows GetIfTable2".into(),
        });
        if interfaces.len() > MAX_INTERFACES {
            break;
        }
    });
    visit!("addresses", GetUnicastIpAddressTable(AF_UNSPEC), row, {
        if let Some(interface) = interfaces
            .iter_mut()
            .find(|i| i.index == row.InterfaceIndex)
        {
            if let Some(ip) = sockaddr_ip(&row.Address) {
                if interface.addresses.len() <= 64 {
                    interface.addresses.push(Address {
                        address: ip.to_string(),
                        prefix_len: Some(row.OnLinkPrefixLength),
                    });
                }
            }
        }
    });
    let mut routes = Vec::new();
    visit!("routes", GetIpForwardTable2(AF_UNSPEC), row, {
        if let Some(ip) = sockaddr_ip(&row.DestinationPrefix.Prefix) {
            routes.push(Route {
                destination: format!("{ip}/{}", row.DestinationPrefix.PrefixLength),
                gateway: sockaddr_ip(&row.NextHop).map(|v| v.to_string()),
                interface_id: Some(row.InterfaceIndex.to_string()),
                flags: vec![format!("metric={}", row.Metric)],
                source: "Windows GetIpForwardTable2".into(),
            });
            if routes.len() > MAX_ROUTES {
                break;
            }
        }
    });
    (interfaces, routes, issues)
}

pub(super) async fn dns() -> (Vec<Resolver>, Vec<Issue>) {
    #[cfg(windows)]
    {
        let (adapters, policy) = tokio::join!(
            tokio::task::spawn_blocking(native_adapter_dns),
            read_effective_nrpt(),
        );
        let mut issues = vec![];
        let mut resolvers = match adapters {
            Ok(Ok(rows)) => rows,
            Ok(Err(error)) => {
                issues.push(issue("dns", error));
                vec![]
            }
            Err(error) => {
                issues.push(issue("dns", error));
                vec![]
            }
        };
        match policy {
            Ok(value) => resolvers.extend(value),
            Err(error) => issues.push(issue(
                "nrpt",
                format!("Effective NRPT query failed; policy is unknown: {error}"),
            )),
        }
        (resolvers, issues)
    }
    #[cfg(not(windows))]
    {
        (vec![], vec![])
    }
}

#[cfg(windows)]
async fn read_effective_nrpt() -> io::Result<Vec<Resolver>> {
    match tokio::task::spawn_blocking(has_nrpt_policy_subkeys).await {
        Ok(Ok(false)) => return Ok(vec![]),
        Ok(Ok(true)) | Ok(Err(_)) | Err(_) => {}
    }
    let value = powershell(
        "$ErrorActionPreference='Stop'; $items=@(Get-DnsClientNrptPolicy -Effective | Select-Object Namespace,NameServers,DirectAccessDnsServers,QueryPolicy); ConvertTo-Json -InputObject $items -Compress -Depth 5",
    )
    .await?;
    nrpt(&value)
}

#[cfg(windows)]
fn has_nrpt_policy_subkeys() -> io::Result<bool> {
    use windows_sys::Win32::{
        Foundation::{
            ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS,
        },
        System::Registry::{
            RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
        },
    };

    struct RegKey(HKEY);
    impl Drop for RegKey {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { RegCloseKey(self.0) };
            }
        }
    }

    const NRPT_PATHS: [&str; 2] = [
        r"SOFTWARE\Policies\Microsoft\Windows NT\DNSClient\DnsPolicyConfig",
        r"SYSTEM\CurrentControlSet\Services\Dnscache\Parameters\DnsPolicyConfig",
    ];
    for path in NRPT_PATHS {
        let subkey: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        let mut hkey = std::ptr::null_mut();
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                subkey.as_ptr(),
                0,
                KEY_READ,
                &mut hkey,
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            continue;
        }
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let key = RegKey(hkey);
        let mut name = [0u16; 256];
        let mut name_len = name.len() as u32;
        let enum_status = unsafe {
            RegEnumKeyExW(
                key.0,
                0,
                name.as_mut_ptr(),
                &mut name_len,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        match enum_status {
            ERROR_SUCCESS | ERROR_MORE_DATA => return Ok(true),
            ERROR_NO_MORE_ITEMS => continue,
            other => return Err(io::Error::from_raw_os_error(other as i32)),
        }
    }
    Ok(false)
}

#[cfg(windows)]
fn native_adapter_dns() -> io::Result<Vec<Resolver>> {
    use std::net::{Ipv4Addr, Ipv6Addr};
    use windows_sys::Win32::{
        Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_NO_DATA, ERROR_SUCCESS},
        NetworkManagement::IpHelper::{
            GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_FRIENDLY_NAME,
            GAA_FLAG_SKIP_MULTICAST, GAA_FLAG_SKIP_UNICAST, IP_ADAPTER_ADDRESSES_LH,
        },
        Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6},
    };

    let flags = GAA_FLAG_SKIP_UNICAST
        | GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_FRIENDLY_NAME;
    // u64 backing ensures 8-byte alignment for IP_ADAPTER_ADDRESSES_LH.
    let mut buffer = vec![0u64; 2048];
    let mut size = (buffer.len() * std::mem::size_of::<u64>()) as u32;
    let mut status = ERROR_BUFFER_OVERFLOW;
    for _ in 0..4 {
        status = unsafe {
            GetAdaptersAddresses(
                u32::from(AF_UNSPEC),
                flags,
                std::ptr::null(),
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if status != ERROR_BUFFER_OVERFLOW {
            break;
        }
        buffer.resize((size as usize).div_ceil(std::mem::size_of::<u64>()), 0);
    }
    if status == ERROR_NO_DATA {
        return Ok(vec![]);
    }
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }

    let mut resolvers = Vec::new();
    let mut ptr = buffer.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while !ptr.is_null() {
        let adapter = unsafe { &*ptr };
        let if_index = unsafe { adapter.Anonymous1.Anonymous.IfIndex };
        let ipv6_index = adapter.Ipv6IfIndex;
        let mut v4_servers = Vec::new();
        let mut v6_servers = Vec::new();

        let mut dns_ptr = adapter.FirstDnsServerAddress;
        while !dns_ptr.is_null() {
            let dns = unsafe { &*dns_ptr };
            let sockaddr = dns.Address.lpSockaddr;
            let len = dns.Address.iSockaddrLength;
            if !sockaddr.is_null() && len >= std::mem::size_of::<u16>() as i32 {
                let family = unsafe { (*sockaddr).sa_family };
                if family == AF_INET && len >= std::mem::size_of::<SOCKADDR_IN>() as i32 {
                    let sin = unsafe { &*sockaddr.cast::<SOCKADDR_IN>() };
                    let ip = Ipv4Addr::from(unsafe { sin.sin_addr.S_un.S_addr }.to_ne_bytes());
                    v4_servers.push(ip.to_string());
                } else if family == AF_INET6 && len >= std::mem::size_of::<SOCKADDR_IN6>() as i32 {
                    let sin6 = unsafe { &*sockaddr.cast::<SOCKADDR_IN6>() };
                    let ip = Ipv6Addr::from(unsafe { sin6.sin6_addr.u.Byte });
                    let segments = ip.segments();
                    // Windows injects legacy stateless site-local fec0:0:0:ffff::1..3
                    // placeholders when an interface has no configured IPv6 DNS servers.
                    let is_site_local_placeholder = segments[..4] == [0xfec0, 0, 0, 0xffff]
                        && matches!(segments[4..], [0, 0, 0, 1 | 2 | 3]);
                    if !is_site_local_placeholder {
                        let scope_id = unsafe { sin6.Anonymous.sin6_scope_id };
                        if ip.is_unicast_link_local() && scope_id != 0 {
                            v6_servers.push(format!("{ip}%{scope_id}"));
                        } else {
                            v6_servers.push(ip.to_string());
                        }
                    }
                }
            }
            dns_ptr = dns.Next;
        }

        if !v4_servers.is_empty() {
            let id = if if_index != 0 { if_index } else { ipv6_index };
            resolvers.push(Resolver {
                id: format!("windows:{id}:2"),
                source: "Windows GetAdaptersAddresses".into(),
                interface_id: Some(id.to_string()),
                scope: "link".into(),
                domains: vec![],
                servers: v4_servers,
                priority: None,
                flags: vec![],
            });
        }
        if !v6_servers.is_empty() {
            let id = if ipv6_index != 0 { ipv6_index } else { if_index };
            resolvers.push(Resolver {
                id: format!("windows:{id}:23"),
                source: "Windows GetAdaptersAddresses".into(),
                interface_id: Some(id.to_string()),
                scope: "link".into(),
                domains: vec![],
                servers: v6_servers,
                priority: None,
                flags: vec![],
            });
        }
        ptr = adapter.Next;
    }
    Ok(resolvers)
}

fn nrpt(value: &Value) -> io::Result<Vec<Resolver>> {
    rows(value)
        .into_iter()
        .enumerate()
        .map(|(index, v)| {
            if !v.is_object()
                || !v
                    .get("Namespace")
                    .is_some_and(|v| v.is_array() || v.is_string())
            {
                return Err(io::Error::other("invalid effective NRPT policy response"));
            }
            Ok(Resolver {
                id: format!("windows:nrpt:{index}"),
                source: "Windows effective NRPT".into(),
                interface_id: None,
                scope: "policy".into(),
                domains: strings(&v["Namespace"]),
                servers: strings(&v["NameServers"]),
                priority: None,
                flags: vec![
                    format!("QueryPolicy={}", v["QueryPolicy"]),
                    format!("DirectAccessDnsServers={}", v["DirectAccessDnsServers"]),
                ],
            })
        })
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn effective_nrpt_preserves_namespaces_and_servers() {
        let value = serde_json::json!([{ "Namespace": [".corp.test"], "NameServers": "10.0.0.53,10.0.0.54", "QueryPolicy": 0 }]);
        let rows = nrpt(&value).unwrap();
        assert_eq!(rows[0].domains, [".corp.test"]);
        assert_eq!(rows[0].servers, ["10.0.0.53", "10.0.0.54"]);
        assert_eq!(rows[0].scope, "policy");
        assert!(rows[0].interface_id.is_none());
    }
    #[test]
    fn malformed_policy_is_distinct_from_no_effective_rules() {
        assert!(nrpt(&serde_json::json!([])).unwrap().is_empty());
        assert!(nrpt(&serde_json::json!({"unexpected": true})).is_err());
        assert!(nrpt(&serde_json::json!("denied")).is_err());
    }
}
