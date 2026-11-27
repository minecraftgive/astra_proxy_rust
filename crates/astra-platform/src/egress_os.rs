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

#[cfg(unix)]
pub fn bind_interface(socket: &impl AsRawFd, interface: Option<&str>, ipv4: bool) -> Result<()> {
    let Some(interface) = interface else {
        return Ok(());
    };
    let name = CString::new(interface)?;
    #[cfg(target_os = "macos")]
    {
        let index = unsafe { libc::if_nametoindex(name.as_ptr()) };
        ensure!(index != 0, "unknown egress interface {interface}");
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
                "TUN IPv6 link-local destination requires tun.interface with a physical egress",
            )?;
            #[cfg(windows)]
            let index = interface_index(interface)?;
            #[cfg(unix)]
            let index = {
                let name = CString::new(interface)?;
                let index = unsafe { libc::if_nametoindex(name.as_ptr()) };
                ensure!(index != 0, "unknown egress interface {interface}");
                index
            };
            address.set_scope_id(index);
        }
    }
    Ok(address)
}
