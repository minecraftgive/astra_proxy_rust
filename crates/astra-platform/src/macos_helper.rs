//! Persistent macOS privileged helper (`astra-helper`) IPC protocol,
//! `SCM_RIGHTS` file-descriptor passing, peer authentication, and session-leased daemon.
#![cfg(target_os = "macos")]

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    ffi::OsStr,
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{
            ffi::OsStrExt,
            fs::PermissionsExt,
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

/// Default Unix domain socket path for the persistent macOS privileged helper.
pub const DEFAULT_SOCKET_PATH: &str = "/var/run/org.astra-network.astra-helper.sock";

/// Environment variable overriding the helper socket path (used by tests and custom installs).
pub const SOCKET_ENV_VAR: &str = "ASTRA_HELPER_SOCK";

/// Wire protocol version negotiated via [`HelperRequest::Ping`].
pub const PROTOCOL_VERSION: u32 = 1;

const MAX_FRAME_BYTES: usize = 256 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_millis(100);
const RPC_TIMEOUT: Duration = Duration::from_secs(10);
const AVAILABILITY_CACHE_TTL: Duration = Duration::from_secs(1);

// macOS <sys/un.h> constants for peer credentials.
const SOL_LOCAL: libc::c_int = 0;
const LOCAL_PEERCRED: libc::c_int = 0x001;
const LOCAL_PEERPID: libc::c_int = 0x002;
const PROC_PIDPATHINFO_MAXSIZE: usize = 4096;

extern "C" {
    fn proc_pidpath(pid: libc::c_int, buffer: *mut libc::c_void, buffersize: u32) -> libc::c_int;
}

/// Resolve the helper Unix domain socket path (`ASTRA_HELPER_SOCK` or default).
pub fn socket_path() -> PathBuf {
    if let Some(raw) = std::env::var_os(SOCKET_ENV_VAR) {
        if !raw.is_empty() {
            return PathBuf::from(raw);
        }
    }
    PathBuf::from(DEFAULT_SOCKET_PATH)
}

fn is_test_socket_override() -> bool {
    std::env::var_os(SOCKET_ENV_VAR).is_some_and(|v| !v.is_empty())
}

/// Kernel-verified identity of a connected Unix domain socket peer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerInfo {
    pub uid: u32,
    pub gid: u32,
    pub pid: i32,
    pub binary_path: Option<PathBuf>,
}

/// Read peer credentials (`LOCAL_PEERCRED` / `xucred` + `LOCAL_PEERPID` + `proc_pidpath`).
pub fn peer_info(fd: RawFd) -> io::Result<PeerInfo> {
    let mut cred: libc::xucred = unsafe { std::mem::zeroed() };
    let mut cred_len = std::mem::size_of::<libc::xucred>() as libc::socklen_t;
    let (uid, gid) = if unsafe {
        libc::getsockopt(
            fd,
            SOL_LOCAL,
            LOCAL_PEERCRED,
            (&mut cred as *mut libc::xucred).cast(),
            &mut cred_len,
        )
    } == 0
    {
        let gid = if cred.cr_ngroups > 0 {
            cred.cr_groups[0]
        } else {
            0
        };
        (cred.cr_uid, gid)
    } else {
        let mut uid = 0;
        let mut gid = 0;
        if unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } != 0 {
            return Err(io::Error::last_os_error());
        }
        (uid, gid)
    };

    let mut pid: libc::pid_t = 0;
    let mut pid_len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    if unsafe {
        libc::getsockopt(
            fd,
            SOL_LOCAL,
            LOCAL_PEERPID,
            (&mut pid as *mut libc::pid_t).cast(),
            &mut pid_len,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }

    let binary_path = if pid > 0 {
        process_binary_path(pid)
    } else {
        None
    };

    Ok(PeerInfo {
        uid,
        gid,
        pid,
        binary_path,
    })
}

fn process_binary_path(pid: i32) -> Option<PathBuf> {
    let mut buf = vec![0u8; PROC_PIDPATHINFO_MAXSIZE];
    let len = unsafe { proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if len <= 0 || (len as usize) > buf.len() {
        return None;
    }
    Some(PathBuf::from(OsStr::from_bytes(&buf[..len as usize])))
}

/// If `exe` lives inside `<bundle>.app/Contents/Helpers/<bin>`, return `<bundle>.app/Contents`.
fn app_bundle_contents_dir(exe: &Path) -> Option<PathBuf> {
    let helpers_dir = exe.parent()?;
    if helpers_dir.file_name() != Some(OsStr::new("Helpers")) {
        return None;
    }
    let contents_dir = helpers_dir.parent()?;
    if contents_dir.file_name() != Some(OsStr::new("Contents")) {
        return None;
    }
    let bundle_dir = contents_dir.parent()?;
    if bundle_dir.extension() != Some(OsStr::new("app")) {
        return None;
    }
    Some(contents_dir.to_path_buf())
}

/// Authorize a peer connecting to the helper daemon.
///
/// When running as root without `ASTRA_HELPER_SOCK` test override:
/// - Requires a logged-in macOS user UID (`uid >= 500 || uid == 0`).
/// - If the helper runs inside `<bundle>.app/Contents/Helpers/`, requires the
///   peer binary to reside inside the same `<bundle>.app/Contents/` trust boundary.
pub fn validate_peer_for_helper(
    peer: &PeerInfo,
    helper_euid: u32,
    helper_exe: Option<&Path>,
    test_override: bool,
) -> io::Result<()> {
    if peer.pid <= 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "helper peer PID is unavailable",
        ));
    }
    if helper_euid == 0 && !test_override {
        if peer.uid != 0 && peer.uid < 500 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("helper rejected non-login UID {}", peer.uid),
            ));
        }
        if let Some(exe) = helper_exe {
            let canonical_exe = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
            if let Some(contents_dir) = app_bundle_contents_dir(&canonical_exe) {
                let peer_bin = peer.binary_path.as_deref().ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "helper could not resolve peer executable path",
                    )
                })?;
                let canonical_peer =
                    std::fs::canonicalize(peer_bin).unwrap_or_else(|_| peer_bin.to_path_buf());
                if !canonical_peer.starts_with(&contents_dir) {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!(
                            "helper rejected peer outside app bundle boundary: {}",
                            canonical_peer.display()
                        ),
                    ));
                }
            }
        }
    } else if peer.uid != helper_euid && peer.uid != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "helper rejected peer UID {} (expected {})",
                peer.uid, helper_euid
            ),
        ));
    }
    Ok(())
}

/// Route specification for [`HelperRequest::ApplySessionRoutes`].
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HelperRoute {
    pub cidr: String,
    pub interface: Option<String>,
    pub gateway: Option<IpAddr>,
}

/// Narrowly-scoped macOS system proxy operation for [`HelperRequest::ApplySystemProxy`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HelperProxyOp {
    SetWebProxy {
        service: String,
        host: String,
        port: u16,
    },
    SetSecureWebProxy {
        service: String,
        host: String,
        port: u16,
    },
    SetSocksFirewallProxy {
        service: String,
        host: String,
        port: u16,
    },
    SetWebProxyState {
        service: String,
        enabled: bool,
    },
    SetSecureWebProxyState {
        service: String,
        enabled: bool,
    },
    SetSocksFirewallProxyState {
        service: String,
        enabled: bool,
    },
    SetAutoProxyState {
        service: String,
        enabled: bool,
    },
    SetProxyAutoDiscovery {
        service: String,
        enabled: bool,
    },
}

impl HelperProxyOp {
    /// Convert a validated `networksetup` argv slice into a typed [`HelperProxyOp`].
    pub fn from_networksetup_args(cmd: &[String]) -> Option<Self> {
        if cmd.first().map(String::as_str) != Some("/usr/sbin/networksetup") {
            return None;
        }
        let op = cmd.get(1)?.as_str();
        let service = cmd.get(2)?.clone();
        match (op, cmd.len()) {
            ("-setwebproxy", 5) => Some(Self::SetWebProxy {
                service,
                host: cmd[3].clone(),
                port: cmd[4].parse().ok()?,
            }),
            ("-setsecurewebproxy", 5) => Some(Self::SetSecureWebProxy {
                service,
                host: cmd[3].clone(),
                port: cmd[4].parse().ok()?,
            }),
            ("-setsocksfirewallproxy", 5) => Some(Self::SetSocksFirewallProxy {
                service,
                host: cmd[3].clone(),
                port: cmd[4].parse().ok()?,
            }),
            ("-setwebproxystate", 4) => Some(Self::SetWebProxyState {
                service,
                enabled: parse_on_off(&cmd[3])?,
            }),
            ("-setsecurewebproxystate", 4) => Some(Self::SetSecureWebProxyState {
                service,
                enabled: parse_on_off(&cmd[3])?,
            }),
            ("-setsocksfirewallproxystate", 4) => Some(Self::SetSocksFirewallProxyState {
                service,
                enabled: parse_on_off(&cmd[3])?,
            }),
            ("-setautoproxystate", 4) => Some(Self::SetAutoProxyState {
                service,
                enabled: parse_on_off(&cmd[3])?,
            }),
            ("-setproxyautodiscovery", 4) => Some(Self::SetProxyAutoDiscovery {
                service,
                enabled: parse_on_off(&cmd[3])?,
            }),
            _ => None,
        }
    }

    /// Convert back to canonical `/usr/sbin/networksetup` argv form for `SCPreferences` batching.
    pub fn to_networksetup_args(&self) -> Vec<String> {
        const BIN: &str = "/usr/sbin/networksetup";
        let on_off = |b: bool| if b { "on" } else { "off" }.to_owned();
        match self {
            Self::SetWebProxy {
                service,
                host,
                port,
            } => vec![
                BIN.into(),
                "-setwebproxy".into(),
                service.clone(),
                host.clone(),
                port.to_string(),
            ],
            Self::SetSecureWebProxy {
                service,
                host,
                port,
            } => vec![
                BIN.into(),
                "-setsecurewebproxy".into(),
                service.clone(),
                host.clone(),
                port.to_string(),
            ],
            Self::SetSocksFirewallProxy {
                service,
                host,
                port,
            } => vec![
                BIN.into(),
                "-setsocksfirewallproxy".into(),
                service.clone(),
                host.clone(),
                port.to_string(),
            ],
            Self::SetWebProxyState { service, enabled } => vec![
                BIN.into(),
                "-setwebproxystate".into(),
                service.clone(),
                on_off(*enabled),
            ],
            Self::SetSecureWebProxyState { service, enabled } => vec![
                BIN.into(),
                "-setsecurewebproxystate".into(),
                service.clone(),
                on_off(*enabled),
            ],
            Self::SetSocksFirewallProxyState { service, enabled } => vec![
                BIN.into(),
                "-setsocksfirewallproxystate".into(),
                service.clone(),
                on_off(*enabled),
            ],
            Self::SetAutoProxyState { service, enabled } => vec![
                BIN.into(),
                "-setautoproxystate".into(),
                service.clone(),
                on_off(*enabled),
            ],
            Self::SetProxyAutoDiscovery { service, enabled } => vec![
                BIN.into(),
                "-setproxyautodiscovery".into(),
                service.clone(),
                on_off(*enabled),
            ],
        }
    }
}

fn parse_on_off(raw: &str) -> Option<bool> {
    match raw {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

/// Narrowly-scoped macOS system DNS operation for [`HelperRequest::ApplySystemDns`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HelperDnsOp {
    SetDnsServers {
        service: String,
        servers: Vec<String>,
    },
    SetSearchDomains {
        service: String,
        domains: Vec<String>,
    },
}

impl HelperDnsOp {
    /// Convert a validated `networksetup` DNS argv slice into a typed [`HelperDnsOp`].
    pub fn from_networksetup_args(cmd: &[String]) -> Option<Self> {
        if cmd.first().map(String::as_str) != Some("/usr/sbin/networksetup") || cmd.len() < 4 {
            return None;
        }
        let service = cmd[2].clone();
        let values = cmd[3..].to_vec();
        match cmd[1].as_str() {
            "-setdnsservers" => Some(Self::SetDnsServers {
                service,
                servers: values,
            }),
            "-setsearchdomains" => Some(Self::SetSearchDomains {
                service,
                domains: values,
            }),
            _ => None,
        }
    }

    /// Convert back to canonical `/usr/sbin/networksetup` argv form for `SCPreferences` batching.
    pub fn to_networksetup_args(&self) -> Vec<String> {
        const BIN: &str = "/usr/sbin/networksetup";
        match self {
            Self::SetDnsServers { service, servers } => {
                let mut out = Vec::with_capacity(3 + servers.len());
                out.push(BIN.into());
                out.push("-setdnsservers".into());
                out.push(service.clone());
                out.extend(servers.iter().cloned());
                out
            }
            Self::SetSearchDomains { service, domains } => {
                let mut out = Vec::with_capacity(3 + domains.len());
                out.push(BIN.into());
                out.push("-setsearchdomains".into());
                out.push(service.clone());
                out.extend(domains.iter().cloned());
                out
            }
        }
    }
}

/// Parameters for [`HelperRequest::OpenUtun`] and [`HelperHandlers::open_utun`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UtunSpec {
    pub name: Option<String>,
    pub address: Ipv4Addr,
    pub netmask: Ipv4Addr,
    pub destination: Option<Ipv4Addr>,
    pub ipv6: Option<(Ipv6Addr, u8)>,
    pub mtu: u16,
}

/// Result returned by [`HelperHandlers::open_utun`] and [`HelperClient::open_utun`].
#[derive(Debug)]
pub struct OpenedUtun {
    pub name: String,
    pub mtu: u16,
    pub fd: OwnedFd,
}

/// Narrowly-scoped RPC requests accepted by the privileged helper daemon.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum HelperRequest {
    Ping,
    OpenUtun {
        name: Option<String>,
        address: Ipv4Addr,
        netmask: Ipv4Addr,
        destination: Option<Ipv4Addr>,
        ipv6: Option<(Ipv6Addr, u8)>,
        mtu: u16,
    },
    ApplySessionRoutes {
        add: Vec<HelperRoute>,
        delete: Vec<HelperRoute>,
    },
    ApplySystemProxy {
        ops: Vec<HelperProxyOp>,
        restore_ops: Vec<HelperProxyOp>,
    },
    RestoreSystemProxy {
        ops: Option<Vec<HelperProxyOp>>,
    },
    ApplySystemDns {
        ops: Vec<HelperDnsOp>,
        restore_ops: Vec<HelperDnsOp>,
    },
    RestoreSystemDns {
        ops: Option<Vec<HelperDnsOp>>,
    },
}

/// RPC responses sent by the privileged helper daemon.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum HelperResponse {
    Pong { protocol_version: u32, pid: u32 },
    UtunOpened { name: String, mtu: u16 },
    Ok,
    Error { message: String },
}

/// Validate a [`HelperRoute`] strictly (no flags, whitespace, or shell metacharacters).
pub fn validate_route(route: &HelperRoute) -> io::Result<()> {
    let invalid = |msg: &str| io::Error::new(io::ErrorKind::InvalidInput, msg);
    if route.cidr.is_empty()
        || route.cidr.starts_with('-')
        || route
            .cidr
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err(invalid("invalid route CIDR"));
    }
    let (addr_str, prefix_str) = route
        .cidr
        .split_once('/')
        .ok_or_else(|| invalid("route CIDR missing prefix"))?;
    let addr: IpAddr = addr_str
        .parse()
        .map_err(|_| invalid("invalid route IP address"))?;
    let prefix: u8 = prefix_str
        .parse()
        .map_err(|_| invalid("invalid route prefix length"))?;
    let max_prefix = match addr {
        IpAddr::V4(_) => 32,
        IpAddr::V6(_) => 128,
    };
    if prefix > max_prefix {
        return Err(invalid("route prefix length out of range"));
    }

    if route.interface.is_none() && route.gateway.is_none() {
        return Err(invalid("route must specify interface or gateway"));
    }

    if let Some(iface) = &route.interface {
        validate_interface_name(iface)?;
    }

    if let Some(gw) = route.gateway {
        if gw.is_unspecified() {
            return Err(invalid("route gateway cannot be unspecified"));
        }
        if gw.is_ipv4() != addr.is_ipv4() {
            return Err(invalid("route gateway address family mismatch"));
        }
    }

    Ok(())
}

fn validate_interface_name(name: &str) -> io::Result<()> {
    let invalid = |msg: &str| io::Error::new(io::ErrorKind::InvalidInput, msg);
    if name.is_empty() || name.len() >= libc::IF_NAMESIZE || name.starts_with('-') {
        return Err(invalid("invalid network interface name"));
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return Err(invalid("network interface name contains forbidden characters"));
    }
    Ok(())
}

fn validate_service_name(service: &str) -> io::Result<()> {
    if service.is_empty()
        || service.len() > 128
        || service.starts_with('-')
        || service.bytes().any(|b| b.is_ascii_control())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid macOS network service name",
        ));
    }
    Ok(())
}

fn validate_proxy_host(host: &str) -> io::Result<()> {
    if host.len() > 255
        || host.starts_with('-')
        || host
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid proxy host",
        ));
    }
    Ok(())
}

/// Validate a [`HelperProxyOp`].
pub fn validate_proxy_op(op: &HelperProxyOp) -> io::Result<()> {
    match op {
        HelperProxyOp::SetWebProxy { service, host, .. }
        | HelperProxyOp::SetSecureWebProxy { service, host, .. }
        | HelperProxyOp::SetSocksFirewallProxy { service, host, .. } => {
            validate_service_name(service)?;
            validate_proxy_host(host)
        }
        HelperProxyOp::SetWebProxyState { service, .. }
        | HelperProxyOp::SetSecureWebProxyState { service, .. }
        | HelperProxyOp::SetSocksFirewallProxyState { service, .. }
        | HelperProxyOp::SetAutoProxyState { service, .. }
        | HelperProxyOp::SetProxyAutoDiscovery { service, .. } => validate_service_name(service),
    }
}

/// Validate a [`HelperDnsOp`].
pub fn validate_dns_op(op: &HelperDnsOp) -> io::Result<()> {
    let invalid = |msg: &str| io::Error::new(io::ErrorKind::InvalidInput, msg);
    match op {
        HelperDnsOp::SetDnsServers { service, servers } => {
            validate_service_name(service)?;
            if servers.is_empty() {
                return Err(invalid("DNS servers list cannot be empty"));
            }
            if servers.len() == 1 && servers[0] == "Empty" {
                return Ok(());
            }
            for s in servers {
                s.parse::<IpAddr>()
                    .map_err(|_| invalid("invalid DNS server IP address"))?;
            }
            Ok(())
        }
        HelperDnsOp::SetSearchDomains { service, domains } => {
            validate_service_name(service)?;
            if domains.is_empty() {
                return Err(invalid("DNS search domains list cannot be empty"));
            }
            if domains.len() == 1 && domains[0] == "Empty" {
                return Ok(());
            }
            for d in domains {
                if d.is_empty()
                    || d.len() > 253
                    || d.starts_with('-')
                    || d.eq_ignore_ascii_case("Empty")
                    || d.bytes().any(|b| {
                        !(b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
                    })
                {
                    return Err(invalid("invalid DNS search domain"));
                }
            }
            Ok(())
        }
    }
}

fn validate_utun_spec(spec: &UtunSpec) -> io::Result<()> {
    let invalid = |msg: &str| io::Error::new(io::ErrorKind::InvalidInput, msg);
    if spec.mtu < 576 {
        return Err(invalid("utun MTU must be at least 576"));
    }
    if let Some(name) = &spec.name {
        validate_interface_name(name)?;
        if !name.starts_with("utun") {
            return Err(invalid("macOS TUN name must start with utun"));
        }
    }
    if let Some((_, prefix)) = spec.ipv6 {
        if prefix > 128 {
            return Err(invalid("invalid IPv6 prefix length"));
        }
    }
    Ok(())
}

/// Encode a length-prefixed `bincode` frame and send it, optionally attaching a
/// single file descriptor via `SCM_RIGHTS` on the first `sendmsg` call.
pub fn send_frame_with_fd<T: Serialize>(
    stream: &UnixStream,
    message: &T,
    fd: Option<RawFd>,
) -> io::Result<()> {
    let body = bincode::serialize(message)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if body.is_empty() || body.len() > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "helper frame length out of bounds",
        ));
    }
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
    frame.extend_from_slice(&body);

    let sock_fd = stream.as_raw_fd();
    let mut offset = 0usize;
    let mut pending_fd = fd;

    while offset < frame.len() {
        let mut iov = libc::iovec {
            iov_base: frame[offset..].as_ptr() as *mut libc::c_void,
            iov_len: frame.len() - offset,
        };
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;

        let mut cmsg_buf =
            vec![0u8; unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize];
        if let Some(attach_fd) = pending_fd {
            msg.msg_control = cmsg_buf.as_mut_ptr().cast();
            msg.msg_controllen = cmsg_buf.len() as libc::socklen_t;
            unsafe {
                let cmsg = libc::CMSG_FIRSTHDR(&msg);
                if cmsg.is_null() {
                    return Err(io::Error::other("CMSG_FIRSTHDR returned null"));
                }
                (*cmsg).cmsg_level = libc::SOL_SOCKET;
                (*cmsg).cmsg_type = libc::SCM_RIGHTS;
                (*cmsg).cmsg_len =
                    libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as libc::socklen_t;
                std::ptr::copy_nonoverlapping(
                    (&attach_fd as *const RawFd).cast::<u8>(),
                    libc::CMSG_DATA(cmsg),
                    std::mem::size_of::<RawFd>(),
                );
            }
        }

        let sent = unsafe { libc::sendmsg(sock_fd, &msg, 0) };
        if sent < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if sent == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "sendmsg wrote 0 bytes",
            ));
        }
        offset += sent as usize;
        // Ancillary fd is transmitted with the first successful sendmsg call.
        pending_fd = None;
    }

    Ok(())
}

/// Receive a length-prefixed `bincode` frame and an optional `SCM_RIGHTS` file descriptor.
pub fn recv_frame_with_fd<T: DeserializeOwned>(
    stream: &UnixStream,
) -> io::Result<(T, Option<OwnedFd>)> {
    let sock_fd = stream.as_raw_fd();
    let mut header = [0u8; 4];
    let mut header_read = 0usize;
    let mut received_fd: Option<OwnedFd> = None;

    while header_read < header.len() {
        let mut iov = libc::iovec {
            iov_base: header[header_read..].as_mut_ptr().cast(),
            iov_len: header.len() - header_read,
        };
        let mut cmsg_buf =
            vec![0u8; unsafe { libc::CMSG_SPACE((std::mem::size_of::<RawFd>() * 4) as u32) } as usize];
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cmsg_buf.as_mut_ptr().cast();
        msg.msg_controllen = cmsg_buf.len() as libc::socklen_t;

        let n = unsafe { libc::recvmsg(sock_fd, &mut msg, 0) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "helper socket closed",
            ));
        }
        header_read += n as usize;

        if msg.msg_controllen > 0 {
            unsafe {
                let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
                while !cmsg.is_null() {
                    if (*cmsg).cmsg_level == libc::SOL_SOCKET
                        && (*cmsg).cmsg_type == libc::SCM_RIGHTS
                    {
                        let data_ptr = libc::CMSG_DATA(cmsg);
                        let header_len =
                            data_ptr as usize - cmsg as usize;
                        let data_len = ((*cmsg).cmsg_len as usize).saturating_sub(header_len);
                        let count = data_len / std::mem::size_of::<RawFd>();
                        for i in 0..count {
                            let mut raw_fd: RawFd = -1;
                            std::ptr::copy_nonoverlapping(
                                data_ptr.add(i * std::mem::size_of::<RawFd>()),
                                (&mut raw_fd as *mut RawFd).cast::<u8>(),
                                std::mem::size_of::<RawFd>(),
                            );
                            if raw_fd >= 0 {
                                let _ = libc::fcntl(raw_fd, libc::F_SETFD, libc::FD_CLOEXEC);
                                let owned = OwnedFd::from_raw_fd(raw_fd);
                                if received_fd.is_none() {
                                    received_fd = Some(owned);
                                }
                                // Any unexpected extra fds are dropped (closed) immediately.
                            }
                        }
                    }
                    cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
                }
            }
        }
    }

    let len = u32::from_be_bytes(header) as usize;
    if len == 0 || len > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid helper response frame length",
        ));
    }
    let mut body = vec![0u8; len];
    let mut reader = stream;
    reader.read_exact(&mut body)?;

    let decoded = bincode::deserialize(&body)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok((decoded, received_fd))
}

/// Platform-injected privileged operations implemented by `astra-core`.
pub trait HelperHandlers: Send + Sync + 'static {
    fn open_utun(&self, spec: UtunSpec) -> io::Result<OpenedUtun>;
    fn apply_routes(&self, add: &[HelperRoute], delete: &[HelperRoute]) -> io::Result<()>;
    fn apply_system_proxy(&self, ops: &[HelperProxyOp]) -> io::Result<()>;
    fn apply_system_dns(&self, ops: &[HelperDnsOp]) -> io::Result<()>;
}

#[derive(Default)]
struct SessionLease {
    added_routes: Vec<HelperRoute>,
    proxy_restore: Option<Vec<HelperProxyOp>>,
    dns_restore: Option<Vec<HelperDnsOp>>,
}

impl SessionLease {
    fn rollback<H: HelperHandlers>(&mut self, handlers: &H) {
        if let Some(dns_restore) = self.dns_restore.take() {
            if !dns_restore.is_empty() {
                if let Err(err) = handlers.apply_system_dns(&dns_restore) {
                    tracing::warn!(%err, "helper session rollback failed for system DNS");
                }
            }
        }
        if let Some(proxy_restore) = self.proxy_restore.take() {
            if !proxy_restore.is_empty() {
                if let Err(err) = handlers.apply_system_proxy(&proxy_restore) {
                    tracing::warn!(%err, "helper session rollback failed for system proxy");
                }
            }
        }
        if !self.added_routes.is_empty() {
            let delete: Vec<HelperRoute> = self.added_routes.drain(..).rev().collect();
            if let Err(err) = handlers.apply_routes(&[], &delete) {
                tracing::warn!(%err, "helper session rollback failed for routes");
            }
        }
    }
}

/// Bind and configure permissions on the helper Unix domain socket.
pub fn bind_daemon(socket_path: &Path) -> io::Result<UnixListener> {
    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::remove_file(socket_path) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let listener = UnixListener::bind(socket_path)?;
    let mode = if unsafe { libc::geteuid() == 0 } && !is_test_socket_override() {
        0o666
    } else {
        0o600
    };
    std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(mode))?;
    Ok(listener)
}

/// Run the privileged helper daemon on `socket_path` until terminated.
pub fn run_daemon<H: HelperHandlers>(socket_path: &Path, handlers: Arc<H>) -> io::Result<()> {
    let listener = bind_daemon(socket_path)?;
    serve_daemon(listener, handlers, None)
}

/// Serve helper connections on an already-bound `UnixListener` until `shutdown` is set.
pub fn serve_daemon<H: HelperHandlers>(
    listener: UnixListener,
    handlers: Arc<H>,
    shutdown: Option<Arc<AtomicBool>>,
) -> io::Result<()> {
    if shutdown.is_some() {
        listener.set_nonblocking(true)?;
    }
    let helper_euid = unsafe { libc::geteuid() };
    let helper_exe = std::env::current_exe().ok();
    let test_override = is_test_socket_override();

    loop {
        if shutdown
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
        {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let handlers = Arc::clone(&handlers);
                let helper_exe = helper_exe.clone();
                std::thread::spawn(move || {
                    if let Err(err) = handle_connection(
                        stream,
                        &*handlers,
                        helper_euid,
                        helper_exe.as_deref(),
                        test_override,
                    ) {
                        tracing::debug!(%err, "helper client session ended");
                    }
                });
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

fn handle_connection<H: HelperHandlers>(
    stream: UnixStream,
    handlers: &H,
    helper_euid: u32,
    helper_exe: Option<&Path>,
    test_override: bool,
) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    let peer = peer_info(stream.as_raw_fd())?;
    if let Err(err) = validate_peer_for_helper(&peer, helper_euid, helper_exe, test_override) {
        let _ = send_frame_with_fd(
            &stream,
            &HelperResponse::Error {
                message: err.to_string(),
            },
            None,
        );
        return Err(err);
    }

    let mut lease = SessionLease::default();
    let result = (|| -> io::Result<()> {
        loop {
            let (request, _extra_fd): (HelperRequest, Option<OwnedFd>) =
                match recv_frame_with_fd(&stream) {
                    Ok(frame) => frame,
                    Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
                    Err(err) => return Err(err),
                };

            match request {
                HelperRequest::Ping => {
                    send_frame_with_fd(
                        &stream,
                        &HelperResponse::Pong {
                            protocol_version: PROTOCOL_VERSION,
                            pid: std::process::id(),
                        },
                        None,
                    )?;
                }
                HelperRequest::OpenUtun {
                    name,
                    address,
                    netmask,
                    destination,
                    ipv6,
                    mtu,
                } => {
                    let spec = UtunSpec {
                        name,
                        address,
                        netmask,
                        destination,
                        ipv6,
                        mtu,
                    };
                    match validate_utun_spec(&spec).and_then(|()| handlers.open_utun(spec)) {
                        Ok(opened) => {
                            let response = HelperResponse::UtunOpened {
                                name: opened.name,
                                mtu: opened.mtu,
                            };
                            send_frame_with_fd(&stream, &response, Some(opened.fd.as_raw_fd()))?;
                            // Drop our copy of the utun fd immediately after SCM_RIGHTS handoff.
                            drop(opened.fd);
                        }
                        Err(err) => {
                            send_frame_with_fd(
                                &stream,
                                &HelperResponse::Error {
                                    message: err.to_string(),
                                },
                                None,
                            )?;
                        }
                    }
                }
                HelperRequest::ApplySessionRoutes { add, delete } => {
                    let validated = add
                        .iter()
                        .chain(delete.iter())
                        .try_for_each(validate_route);
                    match validated.and_then(|()| handlers.apply_routes(&add, &delete)) {
                        Ok(()) => {
                            for route in add {
                                if !lease.added_routes.contains(&route) {
                                    lease.added_routes.push(route);
                                }
                            }
                            for route in &delete {
                                lease.added_routes.retain(|r| r != route);
                            }
                            send_frame_with_fd(&stream, &HelperResponse::Ok, None)?;
                        }
                        Err(err) => {
                            send_frame_with_fd(
                                &stream,
                                &HelperResponse::Error {
                                    message: err.to_string(),
                                },
                                None,
                            )?;
                        }
                    }
                }
                HelperRequest::ApplySystemProxy { ops, restore_ops } => {
                    let validated = ops
                        .iter()
                        .chain(restore_ops.iter())
                        .try_for_each(validate_proxy_op);
                    match validated.and_then(|()| handlers.apply_system_proxy(&ops)) {
                        Ok(()) => {
                            if !restore_ops.is_empty() {
                                lease.proxy_restore = Some(restore_ops);
                            }
                            send_frame_with_fd(&stream, &HelperResponse::Ok, None)?;
                        }
                        Err(err) => {
                            send_frame_with_fd(
                                &stream,
                                &HelperResponse::Error {
                                    message: err.to_string(),
                                },
                                None,
                            )?;
                        }
                    }
                }
                HelperRequest::RestoreSystemProxy { ops } => {
                    let recorded = lease.proxy_restore.take();
                    let target = ops.or(recorded).unwrap_or_default();
                    let validated = target.iter().try_for_each(validate_proxy_op);
                    match validated.and_then(|()| {
                        if target.is_empty() {
                            Ok(())
                        } else {
                            handlers.apply_system_proxy(&target)
                        }
                    }) {
                        Ok(()) => {
                            send_frame_with_fd(&stream, &HelperResponse::Ok, None)?;
                        }
                        Err(err) => {
                            send_frame_with_fd(
                                &stream,
                                &HelperResponse::Error {
                                    message: err.to_string(),
                                },
                                None,
                            )?;
                        }
                    }
                }
                HelperRequest::ApplySystemDns { ops, restore_ops } => {
                    let validated = ops
                        .iter()
                        .chain(restore_ops.iter())
                        .try_for_each(validate_dns_op);
                    match validated.and_then(|()| handlers.apply_system_dns(&ops)) {
                        Ok(()) => {
                            if !restore_ops.is_empty() {
                                lease.dns_restore = Some(restore_ops);
                            }
                            send_frame_with_fd(&stream, &HelperResponse::Ok, None)?;
                        }
                        Err(err) => {
                            send_frame_with_fd(
                                &stream,
                                &HelperResponse::Error {
                                    message: err.to_string(),
                                },
                                None,
                            )?;
                        }
                    }
                }
                HelperRequest::RestoreSystemDns { ops } => {
                    let recorded = lease.dns_restore.take();
                    let target = ops.or(recorded).unwrap_or_default();
                    let validated = target.iter().try_for_each(validate_dns_op);
                    match validated.and_then(|()| {
                        if target.is_empty() {
                            Ok(())
                        } else {
                            handlers.apply_system_dns(&target)
                        }
                    }) {
                        Ok(()) => {
                            send_frame_with_fd(&stream, &HelperResponse::Ok, None)?;
                        }
                        Err(err) => {
                            send_frame_with_fd(
                                &stream,
                                &HelperResponse::Error {
                                    message: err.to_string(),
                                },
                                None,
                            )?;
                        }
                    }
                }
            }
        }
    })();

    // Roll back any un-restored session resources on EOF or error.
    lease.rollback(handlers);
    result
}

struct AvailabilityCache {
    path: PathBuf,
    available: bool,
    checked_at: Instant,
}

static AVAILABILITY_CACHE: Mutex<Option<AvailabilityCache>> = Mutex::new(None);

/// Clear the cached [`is_available`] probe result.
pub fn invalidate_availability_cache() {
    if let Ok(mut guard) = AVAILABILITY_CACHE.lock() {
        *guard = None;
    }
}

/// Fast probe (≤100ms, with 1s positive/negative cache keyed by socket path)
/// checking whether the persistent macOS privileged helper is reachable.
pub fn is_available() -> bool {
    let path = socket_path();
    if let Ok(guard) = AVAILABILITY_CACHE.lock() {
        if let Some(cached) = guard.as_ref() {
            if cached.path == path && cached.checked_at.elapsed() < AVAILABILITY_CACHE_TTL {
                return cached.available;
            }
        }
    }

    let available = if !path.exists() {
        false
    } else {
        HelperClient::connect_at(&path, PROBE_TIMEOUT)
            .and_then(|mut client| client.ping())
            .is_ok_and(|(version, _pid)| version == PROTOCOL_VERSION)
    };

    if let Ok(mut guard) = AVAILABILITY_CACHE.lock() {
        *guard = Some(AvailabilityCache {
            path,
            available,
            checked_at: Instant::now(),
        });
    }
    available
}

/// Persistent session client for the macOS privileged helper daemon.
///
/// Keeping this client open maintains the helper's session lease; dropping it
/// triggers automatic server-side rollback of any un-restored routes, proxy, or DNS state.
pub struct HelperClient {
    stream: UnixStream,
}

impl HelperClient {
    /// Connect to the configured helper socket (`ASTRA_HELPER_SOCK` or default).
    pub fn connect() -> io::Result<Self> {
        Self::connect_at(&socket_path(), RPC_TIMEOUT)
    }

    /// Connect to a specific helper socket path with read/write timeouts.
    pub fn connect_at(path: &Path, timeout: Duration) -> io::Result<Self> {
        let stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        Ok(Self { stream })
    }

    fn rpc(&mut self, request: &HelperRequest) -> io::Result<(HelperResponse, Option<OwnedFd>)> {
        send_frame_with_fd(&self.stream, request, None)?;
        let _ = self.stream.flush();
        recv_frame_with_fd(&self.stream)
    }

    /// Ping the helper and return `(protocol_version, helper_pid)`.
    pub fn ping(&mut self) -> io::Result<(u32, u32)> {
        let (resp, _) = self.rpc(&HelperRequest::Ping)?;
        match resp {
            HelperResponse::Pong {
                protocol_version,
                pid,
            } => Ok((protocol_version, pid)),
            HelperResponse::Error { message } => Err(io::Error::other(message)),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected Ping response: {other:?}"),
            )),
        }
    }

    /// Ask the helper to open and configure a macOS `utun` interface and pass
    /// its descriptor back via `SCM_RIGHTS`.
    pub fn open_utun(&mut self, spec: UtunSpec) -> io::Result<OpenedUtun> {
        validate_utun_spec(&spec)?;
        let req = HelperRequest::OpenUtun {
            name: spec.name,
            address: spec.address,
            netmask: spec.netmask,
            destination: spec.destination,
            ipv6: spec.ipv6,
            mtu: spec.mtu,
        };
        let (resp, fd) = self.rpc(&req)?;
        match resp {
            HelperResponse::UtunOpened { name, mtu } => {
                let fd = fd.ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "helper did not attach utun file descriptor",
                    )
                })?;
                Ok(OpenedUtun { name, mtu, fd })
            }
            HelperResponse::Error { message } => Err(io::Error::other(message)),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected OpenUtun response: {other:?}"),
            )),
        }
    }

    /// Add and/or delete routes tracked by this helper session lease.
    pub fn apply_routes(
        &mut self,
        add: Vec<HelperRoute>,
        delete: Vec<HelperRoute>,
    ) -> io::Result<()> {
        for r in add.iter().chain(delete.iter()) {
            validate_route(r)?;
        }
        let (resp, _) = self.rpc(&HelperRequest::ApplySessionRoutes { add, delete })?;
        expect_ok(resp)
    }

    /// Apply macOS system proxy updates via in-process `SCPreferences` as root,
    /// recording `restore_ops` on the session lease for crash auto-rollback.
    pub fn apply_system_proxy(
        &mut self,
        ops: Vec<HelperProxyOp>,
        restore_ops: Vec<HelperProxyOp>,
    ) -> io::Result<()> {
        for op in ops.iter().chain(restore_ops.iter()) {
            validate_proxy_op(op)?;
        }
        let (resp, _) = self.rpc(&HelperRequest::ApplySystemProxy { ops, restore_ops })?;
        expect_ok(resp)
    }

    /// Restore macOS system proxy settings and clear the session lease backup.
    pub fn restore_system_proxy(&mut self, ops: Option<Vec<HelperProxyOp>>) -> io::Result<()> {
        if let Some(ops_ref) = &ops {
            for op in ops_ref {
                validate_proxy_op(op)?;
            }
        }
        let (resp, _) = self.rpc(&HelperRequest::RestoreSystemProxy { ops })?;
        expect_ok(resp)
    }

    /// Apply macOS system DNS updates via in-process `SCPreferences` as root,
    /// recording `restore_ops` on the session lease for crash auto-rollback.
    pub fn apply_system_dns(
        &mut self,
        ops: Vec<HelperDnsOp>,
        restore_ops: Vec<HelperDnsOp>,
    ) -> io::Result<()> {
        for op in ops.iter().chain(restore_ops.iter()) {
            validate_dns_op(op)?;
        }
        let (resp, _) = self.rpc(&HelperRequest::ApplySystemDns { ops, restore_ops })?;
        expect_ok(resp)
    }

    /// Restore macOS system DNS settings and clear the session lease backup.
    pub fn restore_system_dns(&mut self, ops: Option<Vec<HelperDnsOp>>) -> io::Result<()> {
        if let Some(ops_ref) = &ops {
            for op in ops_ref {
                validate_dns_op(op)?;
            }
        }
        let (resp, _) = self.rpc(&HelperRequest::RestoreSystemDns { ops })?;
        expect_ok(resp)
    }
}

fn expect_ok(resp: HelperResponse) -> io::Result<()> {
    match resp {
        HelperResponse::Ok => Ok(()),
        HelperResponse::Error { message } => Err(io::Error::other(message)),
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected helper response: {other:?}"),
        )),
    }
}

#[cfg(test)]
#[path = "test/macos_helper_test.rs"]
mod tests;
