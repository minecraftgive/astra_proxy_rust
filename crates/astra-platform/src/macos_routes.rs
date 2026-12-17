//! In-process macOS routing table inspection via `sysctl(NET_RT_DUMP)` and
//! `PF_ROUTE` `RTM_GET`, avoiding `/usr/sbin/netstat` and `/sbin/route` spawns.

use std::{
    collections::{BTreeMap, HashMap},
    ffi::CStr,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::atomic::{AtomicI32, Ordering},
};

pub const RTF_UP: i32 = 0x1;
pub const RTF_GATEWAY: i32 = 0x2;
pub const RTF_HOST: i32 = 0x4;
pub const RTF_REJECT: i32 = 0x8;
pub const RTF_DYNAMIC: i32 = 0x10;
pub const RTF_MODIFIED: i32 = 0x20;
pub const RTF_DONE: i32 = 0x40;
pub const RTF_DELCLONE: i32 = 0x80;
pub const RTF_CLONING: i32 = 0x100;
pub const RTF_XRESOLVE: i32 = 0x200;
pub const RTF_LLINFO: i32 = 0x400;
pub const RTF_STATIC: i32 = 0x800;
pub const RTF_BLACKHOLE: i32 = 0x1000;
pub const RTF_NOIFREF: i32 = 0x2000;
pub const RTF_PROTO2: i32 = 0x4000;
pub const RTF_PROTO1: i32 = 0x8000;
pub const RTF_PRCLONING: i32 = 0x10000;
pub const RTF_WASCLONED: i32 = 0x20000;
pub const RTF_PROTO3: i32 = 0x40000;
pub const RTF_PINNED: i32 = 0x100000;
pub const RTF_LOCAL: i32 = 0x200000;
pub const RTF_BROADCAST: i32 = 0x400000;
pub const RTF_MULTICAST: i32 = 0x800000;
pub const RTF_IFSCOPE: i32 = 0x1000000;
pub const RTF_CONDEMNED: i32 = 0x2000000;
pub const RTF_IFREF: i32 = 0x4000000;
pub const RTF_PROXY: i32 = 0x8000000;
pub const RTF_ROUTER: i32 = 0x10000000;
pub const RTF_DEAD: i32 = 0x20000000;
pub const RTF_GLOBAL: i32 = 0x40000000;

const RTM_VERSION: u8 = 5;
const RTM_GET: u8 = 0x4;
const NET_RT_DUMP: libc::c_int = 1;

const RTA_DST: i32 = 0x1;
const RTA_GATEWAY: i32 = 0x2;
const RTA_NETMASK: i32 = 0x4;
const RTA_GENMASK: i32 = 0x8;
const RTA_IFP: i32 = 0x10;
const RTA_IFA: i32 = 0x20;
const RTA_AUTHOR: i32 = 0x40;
const RTA_BRD: i32 = 0x80;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtMetrics {
    rmx_locks: u32,
    rmx_mtu: u32,
    rmx_hopcount: u32,
    rmx_expire: i32,
    rmx_recvpipe: u32,
    rmx_sendpipe: u32,
    rmx_ssthresh: u32,
    rmx_rtt: u32,
    rmx_rttvar: u32,
    rmx_pksent: u32,
    rmx_filler: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtMsghdr {
    rtm_msglen: u16,
    rtm_version: u8,
    rtm_type: u8,
    rtm_index: u16,
    rtm_flags: i32,
    rtm_addrs: i32,
    rtm_pid: libc::pid_t,
    rtm_seq: i32,
    rtm_errno: i32,
    rtm_use: i32,
    rtm_inits: u32,
    rtm_rmx: RtMetrics,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MacRouteGateway {
    Ip { addr: IpAddr, scope_id: u16 },
    Link { index: u16, addr: Option<String> },
    Other,
}

impl MacRouteGateway {
    pub fn ip(&self) -> Option<IpAddr> {
        match *self {
            Self::Ip { addr, .. } => Some(addr),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacRoute {
    pub destination: IpAddr,
    pub prefix_len: u8,
    pub gateway: Option<MacRouteGateway>,
    pub interface: String,
    pub interface_index: u16,
    pub flags: i32,
}

impl MacRoute {
    pub fn is_default(&self) -> bool {
        self.prefix_len == 0 && self.destination.is_unspecified()
    }

    pub fn is_up(&self) -> bool {
        (self.flags & RTF_UP) != 0
    }

    pub fn is_gateway(&self) -> bool {
        (self.flags & RTF_GATEWAY) != 0
    }

    pub fn is_host(&self) -> bool {
        (self.flags & RTF_HOST) != 0
    }

    pub fn is_reject_or_blackhole(&self) -> bool {
        (self.flags & (RTF_REJECT | RTF_BLACKHOLE)) != 0
    }

    pub fn is_multicast(&self) -> bool {
        (self.flags & RTF_MULTICAST) != 0
    }

    pub fn is_ifscope(&self) -> bool {
        (self.flags & RTF_IFSCOPE) != 0
    }

    pub fn gateway_ip(&self) -> Option<IpAddr> {
        self.gateway.as_ref().and_then(MacRouteGateway::ip)
    }

    pub fn netstat_flags(&self) -> String {
        format_netstat_flags(self.flags)
    }

    pub fn destination_display(&self) -> String {
        if self.is_default() {
            return "default".to_owned();
        }
        let max_prefix = match self.destination {
            IpAddr::V4(_) => 32,
            IpAddr::V6(_) => 128,
        };
        if self.is_host() || self.prefix_len == max_prefix {
            self.destination.to_string()
        } else {
            format!("{}/{}", self.destination, self.prefix_len)
        }
    }

    pub fn gateway_display(&self, iface_names: Option<&HashMap<u16, String>>) -> Option<String> {
        match self.gateway.as_ref()? {
            MacRouteGateway::Ip { addr, scope_id } => {
                if let IpAddr::V6(v6) = addr {
                    if *scope_id != 0 && needs_kame_scope(&v6.octets()) {
                        let scope_name = iface_names
                            .and_then(|map| map.get(scope_id).cloned())
                            .or_else(|| {
                                (*scope_id == self.interface_index && !self.interface.is_empty())
                                    .then(|| self.interface.clone())
                            })
                            .or_else(|| if_index_to_name(*scope_id));
                        if let Some(name) = scope_name {
                            return Some(format!("{v6}%{name}"));
                        }
                    }
                }
                Some(addr.to_string())
            }
            MacRouteGateway::Link { index, addr } => match addr {
                Some(mac) if !mac.is_empty() => Some(mac.clone()),
                _ => Some(format!("link#{index}")),
            },
            MacRouteGateway::Other => None,
        }
    }
}

/// Darwin `rtsock.c` uses 4-byte sockaddr alignment (not 8-byte).
#[inline]
fn roundup4(len: usize) -> usize {
    if len == 0 {
        4
    } else {
        (len + 3) & !3
    }
}

#[inline]
fn needs_kame_scope(octets: &[u8; 16]) -> bool {
    (octets[0] == 0xfe && (octets[1] & 0xc0) == 0x80)
        || (octets[0] == 0xff && (octets[1] & 0x0f) <= 2)
}

/// Strip KAME embedded scope ID from bytes `[2..4]` of link-local /
/// interface-local multicast IPv6 addresses, returning `(clean_ip, scope_id)`.
#[inline]
fn strip_kame_scope(mut octets: [u8; 16]) -> (Ipv6Addr, u16) {
    if needs_kame_scope(&octets) {
        let scope = u16::from_be_bytes([octets[2], octets[3]]);
        octets[2] = 0;
        octets[3] = 0;
        (Ipv6Addr::from(octets), scope)
    } else {
        (Ipv6Addr::from(octets), 0)
    }
}

struct IfNameIndexGuard(*mut libc::if_nameindex);

impl Drop for IfNameIndexGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: pointer was returned by libc::if_nameindex().
            unsafe { libc::if_freenameindex(self.0) };
        }
    }
}

/// Snapshot interface index -> name map in a single `if_nameindex()` syscall.
pub fn interface_name_map() -> io::Result<HashMap<u16, String>> {
    // SAFETY: libc::if_nameindex takes no arguments and returns a null-terminated
    // array freed by libc::if_freenameindex.
    let raw = unsafe { libc::if_nameindex() };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let _guard = IfNameIndexGuard(raw);
    let mut map = HashMap::new();
    let mut ptr = raw;
    // SAFETY: array is terminated by an entry with if_index == 0 and if_name == NULL.
    unsafe {
        while !ptr.is_null() && (*ptr).if_index != 0 && !(*ptr).if_name.is_null() {
            if let Ok(index) = u16::try_from((*ptr).if_index) {
                let name = CStr::from_ptr((*ptr).if_name)
                    .to_string_lossy()
                    .into_owned();
                map.insert(index, name);
            }
            ptr = ptr.add(1);
        }
    }
    Ok(map)
}

fn if_index_to_name(index: u16) -> Option<String> {
    if index == 0 {
        return None;
    }
    let mut buf = [0u8; libc::IF_NAMESIZE];
    // SAFETY: buf has size IF_NAMESIZE as required by if_indextoname.
    let res = unsafe { libc::if_indextoname(u32::from(index), buf.as_mut_ptr().cast()) };
    if res.is_null() {
        return None;
    }
    // SAFETY: if_indextoname null-terminates buf on success.
    let cstr = unsafe { CStr::from_ptr(res) };
    Some(cstr.to_string_lossy().into_owned())
}

fn parse_sockaddr_ip(slice: &[u8]) -> Option<(IpAddr, u16)> {
    if slice.len() < 2 {
        return None;
    }
    let family = i32::from(slice[1]);
    if family == libc::AF_INET {
        if slice.len() < 8 {
            return None;
        }
        let ip = Ipv4Addr::new(slice[4], slice[5], slice[6], slice[7]);
        Some((IpAddr::V4(ip), 0))
    } else if family == libc::AF_INET6 {
        if slice.len() < 24 {
            return None;
        }
        let mut octets = [0u8; 16];
        octets.copy_from_slice(&slice[8..24]);
        let (ip, scope) = strip_kame_scope(octets);
        Some((IpAddr::V6(ip), scope))
    } else {
        None
    }
}

fn parse_sockaddr_dl(slice: &[u8]) -> Option<(u16, Option<String>, Option<String>)> {
    // Darwin sockaddr_dl layout:
    // 0: sdl_len (u8)
    // 1: sdl_family (u8) == AF_LINK
    // 2..4: sdl_index (u16, native endian)
    // 4: sdl_type (u8)
    // 5: sdl_nlen (u8)
    // 6: sdl_alen (u8)
    // 7: sdl_slen (u8)
    // 8..: sdl_data (name[sdl_nlen], lladdr[sdl_alen])
    if slice.len() < 8 || i32::from(slice[1]) != libc::AF_LINK {
        return None;
    }
    let index = u16::from_ne_bytes([slice[2], slice[3]]);
    let nlen = usize::from(slice[5]);
    let alen = usize::from(slice[6]);
    let name = if nlen > 0 && 8 + nlen <= slice.len() {
        let raw = &slice[8..8 + nlen];
        Some(String::from_utf8_lossy(raw).into_owned())
    } else {
        None
    };
    let lladdr = if alen > 0 && 8 + nlen + alen <= slice.len() {
        let bytes = &slice[8 + nlen..8 + nlen + alen];
        let mut s = String::with_capacity(alen * 3);
        for (i, b) in bytes.iter().enumerate() {
            if i > 0 {
                s.push(':');
            }
            use std::fmt::Write;
            let _ = write!(s, "{b:x}");
        }
        Some(s)
    } else {
        None
    };
    Some((index, name, lladdr))
}

/// Parse a compressed BSD `RTA_NETMASK` sockaddr into `(prefix_len, mask_ip)`.
fn parse_netmask(slice: &[u8], is_v4: bool) -> (u8, IpAddr) {
    let sa_len = slice.first().copied().map(usize::from).unwrap_or(0);
    let avail = sa_len.min(slice.len());
    if is_v4 {
        let mut octets = [0u8; 4];
        if avail > 4 {
            let count = (avail - 4).min(4);
            octets[..count].copy_from_slice(&slice[4..4 + count]);
        }
        let prefix = u32::from_be_bytes(octets).leading_ones() as u8;
        (prefix, IpAddr::V4(Ipv4Addr::from(octets)))
    } else {
        let mut octets = [0u8; 16];
        if avail > 8 {
            let count = (avail - 8).min(16);
            octets[..count].copy_from_slice(&slice[8..8 + count]);
        }
        let prefix = u128::from_be_bytes(octets).leading_ones() as u8;
        (prefix, IpAddr::V6(Ipv6Addr::from(octets)))
    }
}

struct ParsedRtMsg {
    destination: IpAddr,
    prefix_len: u8,
    netmask_ip: Option<IpAddr>,
    gateway: Option<MacRouteGateway>,
    ifp_name: Option<String>,
    interface_index: u16,
    flags: i32,
}

fn parse_rt_msghdr(msg: &[u8]) -> Option<ParsedRtMsg> {
    let hdr_size = std::mem::size_of::<RtMsghdr>();
    if msg.len() < hdr_size {
        return None;
    }
    // SAFETY: msg.len() >= size_of::<RtMsghdr>(); read_unaligned handles any alignment.
    let hdr = unsafe { std::ptr::read_unaligned(msg.as_ptr().cast::<RtMsghdr>()) };
    if hdr.rtm_version != RTM_VERSION {
        return None;
    }
    let mut cursor = hdr_size;
    let mut dst_slice: Option<&[u8]> = None;
    let mut gw_slice: Option<&[u8]> = None;
    let mut mask_slice: Option<&[u8]> = None;
    let mut ifp_slice: Option<&[u8]> = None;

    for bit in [
        RTA_DST,
        RTA_GATEWAY,
        RTA_NETMASK,
        RTA_GENMASK,
        RTA_IFP,
        RTA_IFA,
        RTA_AUTHOR,
        RTA_BRD,
    ] {
        if (hdr.rtm_addrs & bit) == 0 {
            continue;
        }
        if cursor >= msg.len() {
            break;
        }
        let sa_len = usize::from(msg[cursor]);
        let step = roundup4(sa_len);
        let end = (cursor + step).min(msg.len());
        let sa = &msg[cursor..end];
        match bit {
            RTA_DST => dst_slice = Some(sa),
            RTA_GATEWAY => gw_slice = Some(sa),
            RTA_NETMASK => mask_slice = Some(sa),
            RTA_IFP => ifp_slice = Some(sa),
            _ => {}
        }
        cursor = cursor.saturating_add(step);
    }

    let (destination, _) = parse_sockaddr_ip(dst_slice?)?;
    let is_v4 = destination.is_ipv4();
    let max_prefix = if is_v4 { 32 } else { 128 };
    let (prefix_len, netmask_ip) = if (hdr.rtm_flags & RTF_HOST) != 0 {
        (max_prefix, None)
    } else if let Some(mask) = mask_slice {
        let (p, ip) = parse_netmask(mask, is_v4);
        (p, Some(ip))
    } else if destination.is_unspecified() {
        (0, None)
    } else {
        (max_prefix, None)
    };

    let gateway = gw_slice.map(|sa| {
        if let Some((addr, scope_id)) = parse_sockaddr_ip(sa) {
            MacRouteGateway::Ip { addr, scope_id }
        } else if let Some((index, _, lladdr)) = parse_sockaddr_dl(sa) {
            MacRouteGateway::Link {
                index,
                addr: lladdr,
            }
        } else {
            MacRouteGateway::Other
        }
    });

    let ifp_name = ifp_slice
        .and_then(parse_sockaddr_dl)
        .and_then(|(_, name, _)| name);

    Some(ParsedRtMsg {
        destination,
        prefix_len,
        netmask_ip,
        gateway,
        ifp_name,
        interface_index: hdr.rtm_index,
        flags: hdr.rtm_flags,
    })
}

/// Dump the macOS IPv4 and IPv6 routing tables in-process via
/// `sysctl([CTL_NET, PF_ROUTE, 0, AF_UNSPEC, NET_RT_DUMP, 0])` + a single `if_nameindex()`.
pub fn dump_routes() -> io::Result<Vec<MacRoute>> {
    let mut mib: [libc::c_int; 6] = [
        libc::CTL_NET,
        libc::PF_ROUTE,
        0,
        libc::AF_UNSPEC,
        NET_RT_DUMP,
        0,
    ];
    let mut buf: Vec<u8> = Vec::new();
    for _ in 0..4 {
        let mut needed: libc::size_t = 0;
        // SAFETY: querying required buffer size with oldp = NULL.
        let rc = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                mib.len() as libc::c_uint,
                std::ptr::null_mut(),
                &mut needed,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        if needed == 0 {
            return Ok(Vec::new());
        }
        // Add headroom for concurrent route table additions.
        let capacity = needed.saturating_add(needed / 4).saturating_add(4096);
        buf.resize(capacity, 0);
        let mut actual = capacity;
        // SAFETY: buf has length `actual`.
        let rc = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                mib.len() as libc::c_uint,
                buf.as_mut_ptr().cast(),
                &mut actual,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc == 0 {
            buf.truncate(actual);
            break;
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ENOMEM) {
            continue;
        }
        return Err(err);
    }

    let iface_map = interface_name_map()?;
    Ok(parse_sysctl_dump(&buf, &iface_map))
}

fn parse_sysctl_dump(buf: &[u8], iface_map: &HashMap<u16, String>) -> Vec<MacRoute> {
    let hdr_size = std::mem::size_of::<RtMsghdr>();
    let mut routes = Vec::new();
    let mut offset = 0usize;
    while offset + hdr_size <= buf.len() {
        let msglen = usize::from(u16::from_ne_bytes([buf[offset], buf[offset + 1]]));
        if msglen < hdr_size || offset + msglen > buf.len() {
            break;
        }
        let msg = &buf[offset..offset + msglen];
        offset += msglen;

        let Some(parsed) = parse_rt_msghdr(msg) else {
            continue;
        };
        let interface = iface_map
            .get(&parsed.interface_index)
            .cloned()
            .or(parsed.ifp_name)
            .unwrap_or_default();
        routes.push(MacRoute {
            destination: parsed.destination,
            prefix_len: parsed.prefix_len,
            gateway: parsed.gateway,
            interface,
            interface_index: parsed.interface_index,
            flags: parsed.flags,
        });
    }
    routes
}

/// Format macOS `netstat -rn` single-character flags string.
pub fn format_netstat_flags(flags: i32) -> String {
    const TABLE: &[(i32, char)] = &[
        (RTF_UP, 'U'),
        (RTF_GATEWAY, 'G'),
        (RTF_HOST, 'H'),
        (RTF_REJECT, 'R'),
        (RTF_DYNAMIC, 'D'),
        (RTF_MODIFIED, 'M'),
        (RTF_CLONING, 'C'),
        (RTF_XRESOLVE, 'X'),
        (RTF_LLINFO, 'L'),
        (RTF_STATIC, 'S'),
        (RTF_BLACKHOLE, 'B'),
        (RTF_PROTO2, '2'),
        (RTF_PROTO1, '1'),
        (RTF_PRCLONING, 'c'),
        (RTF_WASCLONED, 'W'),
        (RTF_PROTO3, '3'),
        (RTF_LOCAL, 'l'),
        (RTF_BROADCAST, 'b'),
        (RTF_MULTICAST, 'm'),
        (RTF_IFSCOPE, 'I'),
        (RTF_IFREF, 'i'),
        (RTF_PROXY, 'Y'),
        (RTF_ROUTER, 'r'),
        (RTF_GLOBAL, 'g'),
    ];
    let mut out = String::with_capacity(12);
    for &(bit, ch) in TABLE {
        if (flags & bit) != 0 {
            out.push(ch);
        }
    }
    out
}

/// Format Apple `route.c` `<UP,GATEWAY,DONE,...>` flags string.
pub fn format_route_flags(flags: i32) -> String {
    const TABLE: &[(i32, &str)] = &[
        (RTF_UP, "UP"),
        (RTF_GATEWAY, "GATEWAY"),
        (RTF_HOST, "HOST"),
        (RTF_REJECT, "REJECT"),
        (RTF_DYNAMIC, "DYNAMIC"),
        (RTF_MODIFIED, "MODIFIED"),
        (RTF_DONE, "DONE"),
        (RTF_DELCLONE, "DELCLONE"),
        (RTF_CLONING, "CLONING"),
        (RTF_XRESOLVE, "XRESOLVE"),
        (RTF_LLINFO, "LLINFO"),
        (RTF_STATIC, "STATIC"),
        (RTF_BLACKHOLE, "BLACKHOLE"),
        (RTF_NOIFREF, "NOIFREF"),
        (RTF_PROTO2, "PROTO2"),
        (RTF_PROTO1, "PROTO1"),
        (RTF_PRCLONING, "PRCLONING"),
        (RTF_WASCLONED, "WASCLONED"),
        (RTF_PROTO3, "PROTO3"),
        (RTF_PINNED, "PINNED"),
        (RTF_LOCAL, "LOCAL"),
        (RTF_BROADCAST, "BROADCAST"),
        (RTF_MULTICAST, "MULTICAST"),
        (RTF_IFSCOPE, "IFSCOPE"),
        (RTF_CONDEMNED, "CONDEMNED"),
        (RTF_IFREF, "IFREF"),
        (RTF_PROXY, "PROXY"),
        (RTF_ROUTER, "ROUTER"),
        (RTF_DEAD, "DEAD"),
        (RTF_GLOBAL, "GLOBAL"),
    ];
    let mut out = String::from("<");
    let mut first = true;
    for &(bit, name) in TABLE {
        if (flags & bit) != 0 {
            if !first {
                out.push(',');
            }
            out.push_str(name);
            first = false;
        }
    }
    out.push('>');
    out
}

fn masked_network_and_mask(addr: IpAddr, prefix_len: u8) -> (IpAddr, IpAddr) {
    match addr {
        IpAddr::V4(v4) => {
            let mask_u32 = if prefix_len == 0 {
                0
            } else if prefix_len >= 32 {
                u32::MAX
            } else {
                u32::MAX << (32 - prefix_len)
            };
            let net = Ipv4Addr::from(u32::from(v4) & mask_u32);
            (IpAddr::V4(net), IpAddr::V4(Ipv4Addr::from(mask_u32)))
        }
        IpAddr::V6(v6) => {
            let mask_u128 = if prefix_len == 0 {
                0
            } else if prefix_len >= 128 {
                u128::MAX
            } else {
                u128::MAX << (128 - prefix_len)
            };
            let net = Ipv6Addr::from(u128::from(v6) & mask_u128);
            (IpAddr::V6(net), IpAddr::V6(Ipv6Addr::from(mask_u128)))
        }
    }
}

fn push_sockaddr_ip(buf: &mut Vec<u8>, addr: IpAddr) {
    match addr {
        IpAddr::V4(v4) => {
            let mut sin: libc::sockaddr_in = unsafe { std::mem::zeroed() };
            sin.sin_len = std::mem::size_of::<libc::sockaddr_in>() as u8;
            sin.sin_family = libc::AF_INET as libc::sa_family_t;
            sin.sin_addr.s_addr = u32::from_ne_bytes(v4.octets());
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    (&sin as *const libc::sockaddr_in).cast::<u8>(),
                    std::mem::size_of::<libc::sockaddr_in>(),
                )
            };
            buf.extend_from_slice(bytes);
            let pad = roundup4(bytes.len()) - bytes.len();
            buf.resize(buf.len() + pad, 0);
        }
        IpAddr::V6(v6) => {
            let mut sin6: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
            sin6.sin6_len = std::mem::size_of::<libc::sockaddr_in6>() as u8;
            sin6.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            sin6.sin6_addr.s6_addr = v6.octets();
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    (&sin6 as *const libc::sockaddr_in6).cast::<u8>(),
                    std::mem::size_of::<libc::sockaddr_in6>(),
                )
            };
            buf.extend_from_slice(bytes);
            let pad = roundup4(bytes.len()) - bytes.len();
            buf.resize(buf.len() + pad, 0);
        }
    }
}

fn push_empty_sockaddr_dl(buf: &mut Vec<u8>) {
    let mut sdl: libc::sockaddr_dl = unsafe { std::mem::zeroed() };
    sdl.sdl_len = std::mem::size_of::<libc::sockaddr_dl>() as u8;
    sdl.sdl_family = libc::AF_LINK as libc::sa_family_t;
    let bytes = unsafe {
        std::slice::from_raw_parts(
            (&sdl as *const libc::sockaddr_dl).cast::<u8>(),
            std::mem::size_of::<libc::sockaddr_dl>(),
        )
    };
    buf.extend_from_slice(bytes);
    let pad = roundup4(bytes.len()) - bytes.len();
    buf.resize(buf.len() + pad, 0);
}

static RTM_SEQ: AtomicI32 = AtomicI32::new(1);

/// Query a single route via `PF_ROUTE` `RTM_GET` and return the exact JSON
/// fingerprint string matching `/sbin/route -n get`, or `Ok(None)` if no exact
/// `(destination, prefix_len)` route exists.
pub fn route_get_fingerprint(addr: IpAddr, prefix_len: u8) -> io::Result<Option<String>> {
    let max_prefix = match addr {
        IpAddr::V4(_) => 32,
        IpAddr::V6(_) => 128,
    };
    let is_host = prefix_len >= max_prefix;
    let (network_addr, mask_addr) = masked_network_and_mask(addr, prefix_len);

    // SAFETY: creating a PF_ROUTE raw socket requires no privileges for RTM_GET.
    let raw_fd = unsafe { libc::socket(libc::PF_ROUTE, libc::SOCK_RAW, libc::AF_UNSPEC) };
    if raw_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: raw_fd is a valid newly-created descriptor.
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

    let timeout = libc::timeval {
        tv_sec: 2,
        tv_usec: 0,
    };
    // SAFETY: setsockopt with valid timeval.
    let _ = unsafe {
        libc::setsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            (&timeout as *const libc::timeval).cast(),
            std::mem::size_of::<libc::timeval>() as libc::socklen_t,
        )
    };

    let pid = std::process::id() as libc::pid_t;
    let seq = RTM_SEQ.fetch_add(1, Ordering::Relaxed);

    let mut req = Vec::with_capacity(256);
    let hdr_size = std::mem::size_of::<RtMsghdr>();
    req.resize(hdr_size, 0);

    let mut rtm_addrs = RTA_DST | RTA_IFP;
    let mut rtm_flags = RTF_UP | RTF_GATEWAY | RTF_STATIC;
    push_sockaddr_ip(&mut req, network_addr);
    if is_host {
        rtm_flags |= RTF_HOST;
    } else {
        rtm_addrs |= RTA_NETMASK;
        push_sockaddr_ip(&mut req, mask_addr);
    }
    push_empty_sockaddr_dl(&mut req);

    let hdr = RtMsghdr {
        rtm_msglen: req.len() as u16,
        rtm_version: RTM_VERSION,
        rtm_type: RTM_GET,
        rtm_index: 0,
        rtm_flags,
        rtm_addrs,
        rtm_pid: pid,
        rtm_seq: seq,
        rtm_errno: 0,
        rtm_use: 0,
        rtm_inits: 0,
        rtm_rmx: RtMetrics::default(),
    };
    // SAFETY: req has at least hdr_size bytes.
    unsafe {
        std::ptr::write_unaligned(req.as_mut_ptr().cast::<RtMsghdr>(), hdr);
    }

    // SAFETY: valid fd and buffer.
    let written = unsafe { libc::write(fd.as_raw_fd(), req.as_ptr().cast(), req.len()) };
    if written < 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            return Ok(None);
        }
        return Err(err);
    }

    let mut reply_buf = [0u8; 2048];
    for _ in 0..64 {
        // SAFETY: valid fd and buffer.
        let n = unsafe {
            libc::read(
                fd.as_raw_fd(),
                reply_buf.as_mut_ptr().cast(),
                reply_buf.len(),
            )
        };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        let n = n as usize;
        if n < hdr_size {
            continue;
        }
        // SAFETY: n >= hdr_size.
        let rhdr = unsafe { std::ptr::read_unaligned(reply_buf.as_ptr().cast::<RtMsghdr>()) };
        if rhdr.rtm_version != RTM_VERSION
            || rhdr.rtm_type != RTM_GET
            || rhdr.rtm_pid != pid
            || rhdr.rtm_seq != seq
        {
            continue;
        }
        if rhdr.rtm_errno != 0 {
            if rhdr.rtm_errno == libc::ESRCH {
                return Ok(None);
            }
            return Err(io::Error::from_raw_os_error(rhdr.rtm_errno));
        }

        let msg_len = usize::from(rhdr.rtm_msglen).min(n);
        let Some(parsed) = parse_rt_msghdr(&reply_buf[..msg_len]) else {
            return Ok(None);
        };
        // Exact destination AND prefix length match (fixes fallback e.g. ::/1 -> ::/0).
        if parsed.destination != network_addr || parsed.prefix_len != prefix_len {
            return Ok(None);
        }

        let interface = parsed
            .ifp_name
            .filter(|s| !s.is_empty())
            .or_else(|| if_index_to_name(parsed.interface_index));

        let mut stable: BTreeMap<&'static str, String> = BTreeMap::new();
        let dest_str = match parsed.destination {
            IpAddr::V4(v4) if v4.is_unspecified() && parsed.prefix_len == 0 => "default".to_owned(),
            other => other.to_string(),
        };
        stable.insert("destination", dest_str);

        if (parsed.flags & RTF_HOST) == 0 {
            if let Some(mask_ip) = parsed.netmask_ip {
                let mask_str = if parsed.prefix_len == 0 {
                    "default".to_owned()
                } else {
                    mask_ip.to_string()
                };
                stable.insert("mask", mask_str);
            }
        }

        if (parsed.flags & RTF_GATEWAY) != 0 {
            if let Some(MacRouteGateway::Ip { addr: gw, scope_id }) = parsed.gateway {
                let gw_str = match gw {
                    IpAddr::V6(v6) if scope_id != 0 && needs_kame_scope(&v6.octets()) => {
                        let scope_name = if scope_id == parsed.interface_index {
                            interface.clone()
                        } else {
                            None
                        }
                        .or_else(|| if_index_to_name(scope_id));
                        match scope_name {
                            Some(name) => format!("{v6}%{name}"),
                            None => v6.to_string(),
                        }
                    }
                    other => other.to_string(),
                };
                stable.insert("gateway", gw_str);
            }
        }

        if let Some(iface) = interface {
            stable.insert("interface", iface);
        }
        stable.insert("flags", format_route_flags(parsed.flags));

        let json = serde_json::to_string(&stable)
            .map_err(|err| io::Error::other(format!("serialize route fingerprint: {err}")))?;
        return Ok(Some(json));
    }

    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "PF_ROUTE RTM_GET did not receive a matching reply",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kame_scope_is_stripped_for_link_local_and_multicast_only() {
        let ll: [u8; 16] = [
            0xfe, 0x80, 0x00, 0x0c, 0, 0, 0, 0, 0x88, 0xf2, 0xce, 0xff, 0xfe, 0x2a, 0x0f, 0x64,
        ];
        let (ip, scope) = strip_kame_scope(ll);
        assert_eq!(ip, "fe80::88f2:ceff:fe2a:f64".parse::<Ipv6Addr>().unwrap());
        assert_eq!(scope, 12);

        let global: [u8; 16] = [
            0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ];
        let (ip, scope) = strip_kame_scope(global);
        assert_eq!(ip, "2001:db8::1".parse::<Ipv6Addr>().unwrap());
        assert_eq!(scope, 0);
    }

    #[test]
    fn roundup4_matches_darwin_rtsock() {
        assert_eq!(roundup4(0), 4);
        assert_eq!(roundup4(1), 4);
        assert_eq!(roundup4(4), 4);
        assert_eq!(roundup4(5), 8);
        assert_eq!(roundup4(16), 16);
        assert_eq!(roundup4(28), 28);
    }

    #[test]
    fn compressed_netmask_parses_v4_and_v6() {
        // /0 compressed (sa_len = 0)
        assert_eq!(parse_netmask(&[0, 0, 0, 0], true).0, 0);
        assert_eq!(parse_netmask(&[0, 0, 0, 0], false).0, 0);
        // 255.0.0.0 compressed to 5 bytes
        let (p, ip) = parse_netmask(&[5, 2, 0, 0, 255, 0, 0, 0], true);
        assert_eq!(p, 8);
        assert_eq!(ip, IpAddr::V4(Ipv4Addr::new(255, 0, 0, 0)));
        // ff00:: compressed to 9 bytes
        let (p, ip) = parse_netmask(&[9, 30, 0, 0, 0, 0, 0, 0, 0xff, 0, 0, 0], false);
        assert_eq!(p, 8);
        assert_eq!(ip, IpAddr::V6("ff00::".parse().unwrap()));
    }

    #[test]
    fn dump_routes_succeeds_on_live_macos_host() {
        let routes = dump_routes().expect("sysctl NET_RT_DUMP should succeed");
        assert!(!routes.is_empty(), "live routing table should not be empty");
        assert!(
            routes.iter().any(|r| r.destination == IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))
                || r.destination == IpAddr::V4(Ipv4Addr::new(127, 0, 0, 0))),
            "expected loopback route in sysctl dump"
        );
    }

    #[test]
    fn rtm_get_fingerprint_matches_sbin_route_on_live_routes() {
        for (cidr, addr, prefix) in [
            ("127.0.0.0/8", IpAddr::V4(Ipv4Addr::new(127, 0, 0, 0)), 8u8),
            ("0.0.0.0/0", IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0u8),
            ("::1/128", IpAddr::V6(Ipv6Addr::LOCALHOST), 128u8),
            ("::/0", IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0u8),
            ("ff00::/8", IpAddr::V6("ff00::".parse().unwrap()), 8u8),
        ] {
            let Ok(out) = std::process::Command::new("/sbin/route")
                .args([
                    "-n",
                    "get",
                    if addr.is_ipv4() { "-inet" } else { "-inet6" },
                    "-net",
                    cidr,
                ])
                .output()
            else {
                continue;
            };
            if !out.status.success() {
                continue;
            }
            let text = String::from_utf8_lossy(&out.stdout);
            let fields: BTreeMap<_, _> = text
                .lines()
                .filter_map(|l| l.trim().split_once(':'))
                .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
                .collect();
            let mut stable = BTreeMap::new();
            for key in ["destination", "mask", "gateway", "interface", "flags"] {
                if let Some(v) = fields.get(key) {
                    stable.insert(key, v);
                }
            }
            let expected_json = serde_json::to_string(&stable).unwrap();
            let actual = route_get_fingerprint(addr, prefix).unwrap();
            assert_eq!(
                actual.as_deref(),
                Some(expected_json.as_str()),
                "mismatch for {cidr}"
            );
        }

        // Absent ::/1 must return None rather than falsely matching ::/0!
        assert_eq!(
            route_get_fingerprint(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 1).unwrap(),
            None
        );
    }
}
