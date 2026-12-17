//! OS-specific egress interface lookup, socket binding, and IPv6 link-local scoping.
use anyhow::{ensure, Context, Result};
#[cfg(windows)]
use std::os::windows::io::AsRawSocket;
#[cfg(unix)]
use std::{ffi::CString, os::fd::AsRawFd};
#[cfg(windows)]
use windows_sys::Win32::{
    NetworkManagement::{IpHelper::*, Ndis::NET_LUID_LH},
    Networking::WinSock::*,
};

#[cfg(windows)]
pub fn interface_index(interface: &str) -> Result<u32> {
    let mut luid = NET_LUID_LH::default();
    let mut index = 0;
    if let Ok(value) = interface.parse::<u32>() {
        ensure!(value != 0, "interface index must be nonzero");
        check(unsafe { ConvertInterfaceIndexToLuid(value, &mut luid) })
            .context("unknown Windows interface index")?;
        return Ok(value);
    }
    ensure!(!interface.contains('\0'), "invalid interface alias");
    let alias: Vec<u16> = interface.encode_utf16().chain(Some(0)).collect();
    check(unsafe { ConvertInterfaceAliasToLuid(alias.as_ptr(), &mut luid) })
        .with_context(|| format!("unknown Windows interface {interface}"))?;
    check(unsafe { ConvertInterfaceLuidToIndex(&luid, &mut index) })?;
    Ok(index)
}

#[cfg(windows)]
fn check(code: u32) -> Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(std::io::Error::from_raw_os_error(code as i32).into())
    }
}

#[cfg(windows)]
pub fn interface_alias(interface: &str) -> Result<String> {
    let mut row = MIB_IF_ROW2 {
        InterfaceIndex: interface_index(interface)?,
        ..Default::default()
    };
    check(unsafe { GetIfEntry2(&mut row) })?;
    Ok(String::from_utf16_lossy(
        &row.Alias[..row
            .Alias
            .iter()
            .position(|c| *c == 0)
            .unwrap_or(row.Alias.len())],
    ))
}

#[cfg(not(windows))]
pub fn interface_alias(interface: &str) -> Result<String> {
    ensure!(!interface.contains('\0'), "invalid interface");
    Ok(interface.to_owned())
}

#[cfg(windows)]
pub fn bind_socket(socket: &impl AsRawSocket, interface: &str, ipv4: bool) -> Result<()> {
    let index = interface_index(interface)?;
    // Windows IP_UNICAST_IF takes network byte order; IPV6_UNICAST_IF takes host order.
    let value = if ipv4 { index.to_be() } else { index };
    let result = unsafe {
        setsockopt(
            socket.as_raw_socket() as SOCKET,
            if ipv4 { IPPROTO_IP } else { IPPROTO_IPV6 },
            if ipv4 { IP_UNICAST_IF } else { IPV6_UNICAST_IF },
            (&value as *const u32).cast(),
            std::mem::size_of_val(&value) as i32,
        )
    };
    if result == SOCKET_ERROR {
        let error = std::io::Error::from_raw_os_error(unsafe { WSAGetLastError() });
        let family = if ipv4 { "IPv4" } else { "IPv6" };
        return Err(error).with_context(|| {
            format!("bind Windows egress interface {interface:?} (index {index}, {family})")
        });
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub fn macos_hardware_ports() -> Vec<(String, String)> {
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    type CachedPorts = (Instant, Vec<(String, String)>);
    static CACHE: OnceLock<Mutex<Option<CachedPorts>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock() {
        if let Some((updated, pairs)) = guard.as_ref() {
            if updated.elapsed() < Duration::from_secs(2) {
                return pairs.clone();
            }
        }
    }
    let pairs = read_macos_hardware_ports();
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((Instant::now(), pairs.clone()));
    }
    pairs
}

#[cfg(target_os = "macos")]
mod macos_sc {
    use std::ffi::{c_char, c_void, CStr};

    type CFArrayRef = *const c_void;
    type CFStringRef = *const c_void;
    type SCNetworkInterfaceRef = *const c_void;
    type CFIndex = isize;
    type CFStringEncoding = u32;

    const K_CF_STRING_ENCODING_UTF8: CFStringEncoding = 0x0800_0100;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(cf: *const c_void);
        fn CFArrayGetCount(the_array: CFArrayRef) -> CFIndex;
        fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: CFIndex) -> *const c_void;
        fn CFStringGetCStringPtr(
            the_string: CFStringRef,
            encoding: CFStringEncoding,
        ) -> *const c_char;
        fn CFStringGetLength(the_string: CFStringRef) -> CFIndex;
        fn CFStringGetMaximumSizeForEncoding(
            length: CFIndex,
            encoding: CFStringEncoding,
        ) -> CFIndex;
        fn CFStringGetCString(
            the_string: CFStringRef,
            buffer: *mut c_char,
            buffer_size: CFIndex,
            encoding: CFStringEncoding,
        ) -> bool;
    }

    #[link(name = "SystemConfiguration", kind = "framework")]
    extern "C" {
        fn SCNetworkInterfaceCopyAll() -> CFArrayRef;
        fn SCNetworkInterfaceGetBSDName(interface: SCNetworkInterfaceRef) -> CFStringRef;
        fn SCNetworkInterfaceGetLocalizedDisplayName(
            interface: SCNetworkInterfaceRef,
        ) -> CFStringRef;
    }

    fn cf_string_to_rust(cf: CFStringRef) -> Option<String> {
        if cf.is_null() {
            return None;
        }
        unsafe {
            let ptr = CFStringGetCStringPtr(cf, K_CF_STRING_ENCODING_UTF8);
            if !ptr.is_null() {
                return CStr::from_ptr(ptr).to_str().ok().map(str::to_owned);
            }
            let len = CFStringGetLength(cf);
            let max = CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) + 1;
            if max <= 0 {
                return None;
            }
            let mut buf = vec![0u8; max as usize];
            if !CFStringGetCString(
                cf,
                buf.as_mut_ptr().cast::<c_char>(),
                max,
                K_CF_STRING_ENCODING_UTF8,
            ) {
                return None;
            }
            CStr::from_ptr(buf.as_ptr().cast::<c_char>())
                .to_str()
                .ok()
                .map(str::to_owned)
        }
    }

    pub(super) fn hardware_ports() -> Option<Vec<(String, String)>> {
        let array = unsafe { SCNetworkInterfaceCopyAll() };
        if array.is_null() {
            return None;
        }
        struct ArrayGuard(CFArrayRef);
        impl Drop for ArrayGuard {
            fn drop(&mut self) {
                unsafe { CFRelease(self.0) };
            }
        }
        let _guard = ArrayGuard(array);
        let count = unsafe { CFArrayGetCount(array) };
        let mut result = Vec::with_capacity(count.max(0) as usize);
        for idx in 0..count {
            let iface = unsafe { CFArrayGetValueAtIndex(array, idx) };
            if iface.is_null() {
                continue;
            }
            let bsd = cf_string_to_rust(unsafe { SCNetworkInterfaceGetBSDName(iface) });
            let name =
                cf_string_to_rust(unsafe { SCNetworkInterfaceGetLocalizedDisplayName(iface) });
            if let (Some(device), Some(port)) = (bsd, name) {
                let device = device.trim();
                let port = port.trim();
                if !device.is_empty() && !port.is_empty() {
                    result.push((device.to_owned(), port.to_owned()));
                }
            }
        }
        Some(result)
    }
}

#[cfg(target_os = "macos")]
fn read_macos_hardware_ports() -> Vec<(String, String)> {
    if let Some(ports) = macos_sc::hardware_ports() {
        return ports;
    }
    let Ok(output) = crate::command::output(
        std::process::Command::new("/usr/sbin/networksetup").arg("-listallhardwareports"),
    ) else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&output.stdout);
    parse_macos_hardware_ports(&text)
}

#[cfg(any(target_os = "macos", test))]
fn parse_macos_hardware_ports(text: &str) -> Vec<(String, String)> {
    let mut result = Vec::new();
    let mut current_port: Option<String> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(port) = trimmed.strip_prefix("Hardware Port:") {
            let port = port.trim();
            current_port = (!port.is_empty()).then(|| port.to_owned());
        } else if let Some(device) = trimmed.strip_prefix("Device:") {
            let device = device.trim();
            if let (Some(port), false) = (current_port.take(), device.is_empty()) {
                result.push((device.to_owned(), port));
            }
        }
    }
    result
}

/// Resolve a user-configured adapter name or friendly alias into the OS kernel/alias identifier.
pub fn resolve_interface_name(interface: &str) -> Result<String> {
    let trimmed = interface.trim();
    ensure!(
        !trimmed.is_empty() && !trimmed.contains('\0') && !trimmed.chars().any(char::is_control),
        "invalid interface {interface:?}"
    );
    #[cfg(windows)]
    {
        return interface_alias(trimmed);
    }
    #[cfg(unix)]
    {
        let raw = CString::new(trimmed)?;
        if unsafe { libc::if_nametoindex(raw.as_ptr()) } != 0 {
            return Ok(trimmed.to_owned());
        }
        #[cfg(target_os = "macos")]
        {
            for (device, port) in macos_hardware_ports() {
                if port.eq_ignore_ascii_case(trimmed) {
                    if let Ok(c_device) = CString::new(device.as_str()) {
                        if unsafe { libc::if_nametoindex(c_device.as_ptr()) } != 0 {
                            return Ok(device);
                        }
                    }
                }
            }
        }
        anyhow::bail!("unknown egress interface {interface}");
    }
}

/// Best-effort human-friendly adapter label (e.g., "Wi-Fi" for "en0" on macOS).
pub fn friendly_interface_name(interface: &str) -> Option<String> {
    let trimmed = interface.trim();
    if trimmed.is_empty() {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        let ports = macos_hardware_ports();
        if let Some((_, port)) = ports.iter().find(|(dev, _)| dev == trimmed) {
            return Some(port.clone());
        }
        if let Some((_, port)) = ports
            .iter()
            .find(|(_, port)| port.eq_ignore_ascii_case(trimmed))
        {
            return Some(port.clone());
        }
    }
    #[cfg(windows)]
    {
        let mut row = MIB_IF_ROW2 {
            InterfaceIndex: interface_index(trimmed).ok()?,
            ..Default::default()
        };
        if check(unsafe { GetIfEntry2(&mut row) }).is_ok() {
            let desc_end = row
                .Description
                .iter()
                .position(|c| *c == 0)
                .unwrap_or(row.Description.len());
            let desc = String::from_utf16_lossy(&row.Description[..desc_end])
                .trim()
                .to_owned();
            let alias_end = row
                .Alias
                .iter()
                .position(|c| *c == 0)
                .unwrap_or(row.Alias.len());
            let alias = String::from_utf16_lossy(&row.Alias[..alias_end])
                .trim()
                .to_owned();
            if !desc.is_empty() && desc != alias {
                return Some(desc);
            }
        }
    }
    None
}

#[cfg(unix)]
fn unix_interface_index(interface: &str) -> Result<u32> {
    if let Ok(name) = CString::new(interface) {
        let index = unsafe { libc::if_nametoindex(name.as_ptr()) };
        if index != 0 {
            return Ok(index);
        }
    }
    let resolved = resolve_interface_name(interface)?;
    let name = CString::new(resolved.as_str())?;
    let index = unsafe { libc::if_nametoindex(name.as_ptr()) };
    ensure!(index != 0, "unknown egress interface {interface}");
    Ok(index)
}

#[cfg(unix)]
pub fn bind_interface(socket: &impl AsRawFd, interface: Option<&str>, ipv4: bool) -> Result<()> {
    let Some(interface) = interface else {
        return Ok(());
    };
    #[cfg(target_os = "macos")]
    {
        let index = unix_interface_index(interface)?;
        let result = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                if ipv4 {
                    libc::IPPROTO_IP
                } else {
                    libc::IPPROTO_IPV6
                },
                if ipv4 {
                    libc::IP_BOUND_IF
                } else {
                    libc::IPV6_BOUND_IF
                },
                &index as *const _ as *const _,
                std::mem::size_of_val(&index) as _,
            )
        };
        ensure!(
            result == 0,
            "bind egress interface: {}",
            std::io::Error::last_os_error()
        );
    }
    #[cfg(target_os = "linux")]
    {
        let _ = ipv4;
        let resolved = resolve_interface_name(interface)?;
        let name = CString::new(resolved.as_str())?;
        let result = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_BINDTODEVICE,
                name.as_ptr() as *const _,
                name.as_bytes_with_nul().len() as _,
            )
        };
        ensure!(
            result == 0,
            "bind egress interface: {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(())
}

#[cfg(windows)]
pub fn bind_interface(
    socket: &impl std::os::windows::io::AsRawSocket,
    interface: Option<&str>,
    ipv4: bool,
) -> Result<()> {
    if let Some(interface) = interface {
        bind_socket(socket, interface, ipv4)?;
    }
    Ok(())
}

/// TUN loses the original IPv6 zone. Reconstruct it from the pinned egress,
/// never from the OS's default link-local route (which can be the TUN itself).
pub fn scoped_destination(
    mut address: std::net::SocketAddr,
    interface: Option<&str>,
) -> Result<std::net::SocketAddr> {
    if let std::net::SocketAddr::V6(ref mut address) = address {
        if address.ip().is_unicast_link_local() {
            let interface = interface.context(
                "TUN IPv6 link-local destination requires egress.interface with a physical egress",
            )?;
            #[cfg(windows)]
            let index = interface_index(interface)?;
            #[cfg(unix)]
            let index = unix_interface_index(interface)?;
            address.set_scope_id(index);
        }
    }
    Ok(address)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_macos_hardware_port_output() {
        let sample = "\
Hardware Port: Wi-Fi\n\
Device: en0\n\
Ethernet Address: a4:83:e7:00:00:01\n\
\n\
Hardware Port: Thunderbolt Bridge\n\
Device: bridge0\n\
Ethernet Address: 82:00:00:00:00:00\n";
        assert_eq!(
            parse_macos_hardware_ports(sample),
            vec![
                ("en0".into(), "Wi-Fi".into()),
                ("bridge0".into(), "Thunderbolt Bridge".into()),
            ]
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_macos_hardware_ports_returns_bsd_devices() {
        let ports = macos_sc::hardware_ports().expect("SCNetworkInterfaceCopyAll succeeded");
        assert!(!ports.is_empty());
        assert!(ports.iter().all(|(dev, name)| !dev.is_empty() && !name.is_empty()));
    }
}
