//! Transparent per-executable transport capture using the netfilter2 WFP driver.
mod events;
mod ffi;
use ffi::{Addr, Api, RuleEx};
use std::{
    collections::HashMap,
    io,
    net::{SocketAddr, SocketAddrV6},
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock, Weak},
    time::Instant,
};
use tokio::sync::mpsc;

pub struct Rule {
    pub path: PathBuf,
    pub binding: u32,
    pub tcp_port: Option<u16>,
}
#[derive(Clone, Copy)]
pub struct TcpContext {
    pub source_pid: u32,
    pub destination: SocketAddr,
}
pub struct Datagram {
    pub endpoint: u64,
    pub binding: u32,
    pub source: SocketAddr,
    pub destination: SocketAddr,
    pub bytes: Vec<u8>,
    pub reply: Reply,
}
pub struct Reply {
    state: Weak<State>,
    endpoint: u64,
    peer: Addr,
    options: Vec<u8>,
    token: Arc<()>,
}

struct Policy {
    binding: u32,
    port: Option<u16>,
}
#[derive(Clone, Copy)]
struct Pending {
    local: SocketAddr,
    endpoint: u64,
    context: TcpContext,
    created: Instant,
}
#[derive(Clone)]
struct UdpEndpoint {
    blocked: bool,
    binding: u32,
    source: SocketAddr,
    token: Arc<()>,
}
struct State {
    api: Api,
    policies: HashMap<String, Policy>,
    output: mpsc::Sender<Datagram>,
    tcp: Mutex<HashMap<(u32, bool, u16), Pending>>,
    endpoints: Mutex<HashMap<u64, UdpEndpoint>>,
    // A reply can race shutdown on a Tokio worker outside nfapi's callback threads.
    active: RwLock<bool>,
}
static INSTANCE: RwLock<Option<Arc<State>>> = RwLock::new(None);
static LIFECYCLE: Mutex<()> = Mutex::new(());
fn state() -> Option<Arc<State>> {
    INSTANCE.read().unwrap_or_else(|e| e.into_inner()).clone()
}
fn path_key(path: &Path) -> String {
    let s = path.as_os_str().to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_lowercase()
}
/// The SDK compares masks against NT device paths, from the end. Prefer the
/// full device path so even short-lived same-name programs avoid callbacks.
fn process_mask(path: &Path) -> io::Result<Vec<u16>> {
    if let Ok(app) = super::AppId::from_path(path) {
        let id = unsafe { &*app.0 };
        let bytes = unsafe { std::slice::from_raw_parts(id.data, id.size as usize) };
        let mut name: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        if name.last() == Some(&0) {
            name.pop();
        }
        if !name.is_empty() && name.len() < 260 {
            return Ok(name);
        }
    }
    // NF_RULE_EX has a fixed-size mask. The callback still checks the whole
    // DOS path for executables under long directories.
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let mask: Vec<_> = format!(r"\{}", name.to_string_lossy().to_lowercase())
        .encode_utf16()
        .collect();
    if mask.len() >= 260 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "executable name exceeds netfilter2 mask size",
        ));
    }
    Ok(mask)
}
fn socket_address(b: &Addr) -> Option<SocketAddr> {
    let port = u16::from_be_bytes([b[2], b[3]]);
    match u16::from_ne_bytes([b[0], b[1]]) {
        2 => Some((<[u8; 4]>::try_from(&b[4..8]).ok()?, port).into()),
        23 => Some(SocketAddr::V6(SocketAddrV6::new(
            <[u8; 16]>::try_from(&b[8..24]).ok()?.into(),
            port,
            0,
            u32::from_ne_bytes(b[24..28].try_into().ok()?),
        ))),
        _ => None,
    }
}
impl State {
    fn policy(&self, pid: u32) -> io::Result<Option<&Policy>> {
        if crate::process_routing::owner::own_process(pid) {
            return Ok(None);
        }
        Ok(self.policies.get(&path_key(&self.image_path(pid)?)))
    }
    fn image_path(&self, pid: u32) -> io::Result<PathBuf> {
        // QueryFullProcessImageNameW returns the same DOS path form as process_bindings.
        crate::process_routing::owner::image_path(pid).or_else(|error| {
            let mut buf = vec![0u16; 32768];
            if unsafe { (self.api.image)(pid, buf.as_mut_ptr(), buf.len() as u32) } == 0 {
                return Err(error);
            }
            let end = buf
                .iter()
                .position(|&c| c == 0)
                .ok_or(io::ErrorKind::InvalidData)?;
            let path = PathBuf::from(std::ffi::OsString::from_wide(&buf[..end]));
            if path.is_absolute() {
                Ok(path)
            } else {
                Err(error)
            }
        })
    }
}
pub struct Capture {
    state: Option<Arc<State>>,
}
impl Capture {
    pub fn open(rules: Vec<Rule>) -> io::Result<(Self, mpsc::Receiver<Datagram>)> {
        let (output, input) = mpsc::channel(256);
        if rules.is_empty() {
            return Ok((Self { state: None }, input));
        }
        let _guard = LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
        if state().is_some() {
            return Err(io::ErrorKind::AddrInUse.into());
        }
        let own = std::env::current_exe()?;
        let own_key = path_key(&own);
        let mut policies = HashMap::new();
        let mut filters = Vec::new();
        let mut names = std::collections::HashSet::new();
        for rule in rules {
            let key = path_key(&rule.path);
            if !rule.path.is_absolute()
                || key == own_key
                || policies
                    .insert(
                        key,
                        Policy {
                            binding: rule.binding,
                            port: rule.tcp_port,
                        },
                    )
                    .is_some()
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid, duplicate or self-referential executable binding",
                ));
            }
            let wide = process_mask(&rule.path)?;
            if !names.insert(wide.clone()) {
                continue;
            }
            const NF_INDICATE_CONNECT_REQUESTS: u32 = 16;
            const NF_FILTER: u32 = 2;
            const NF_D_OUT: u8 = 2;
            let mut sdk_name = [0; 260];
            sdk_name[..wide.len()].copy_from_slice(&wide);
            for (family, protocol, flags) in [
                (2, 6, NF_INDICATE_CONNECT_REQUESTS),
                (23, 6, NF_INDICATE_CONNECT_REQUESTS),
                (2, 17, NF_FILTER),
                (23, 17, NF_FILTER),
            ] {
                let mut filter: RuleEx = unsafe { std::mem::zeroed() };
                filter.protocol = protocol;
                filter.flags = flags;
                filter.direction = if protocol == 6 { NF_D_OUT } else { 0 };
                filter.name = sdk_name;
                filter.family = family;
                // The WFP SDK opts into IPv6 loopback interception only when
                // ::1 appears explicitly in a rule. Put it before the wildcard.
                if family == 23 {
                    let mut loopback = filter;
                    loopback.remote_ip = std::net::Ipv6Addr::LOCALHOST.octets();
                    loopback.remote_mask = [0xff; 16];
                    filters.push(loopback);
                }
                filters.push(filter);
            }
        }
        let api = Api::load(&own.with_file_name("nfapi.dll"))?;
        let instance = Arc::new(State {
            api,
            policies,
            output,
            tcp: Mutex::default(),
            endpoints: Mutex::default(),
            active: RwLock::new(true),
        });
        *INSTANCE.write().unwrap_or_else(|e| e.into_inner()) = Some(instance.clone());
        // Keep Teredo and TCP offload settings, and use the provisioned driver
        // without automatically registering or starting a Windows service.
        const SDK_OPTIONS: u32 = 1 | 2 | 4 | 8;
        unsafe { (instance.api.options)(1, SDK_OPTIONS) };
        let code = unsafe { (instance.api.init)(c"netfilter2".as_ptr(), &events::EVENTS) };
        if code != 0 {
            let err = io::Error::last_os_error();
            INSTANCE.write().unwrap_or_else(|e| e.into_inner()).take();
            return Err(io::Error::other(format!("nf_init(netfilter2) failed ({code}, {err}); verify the driver is running and is not in use by Netch or another Astra instance")));
        }
        let code =
            unsafe { (instance.api.rules)(filters.as_ptr(), filters.len().try_into().unwrap()) };
        if code != 0 {
            unsafe { (instance.api.free)() };
            INSTANCE.write().unwrap_or_else(|e| e.into_inner()).take();
            return Err(io::Error::other(format!("nf_setRulesEx failed ({code})")));
        }
        Ok((
            Self {
                state: Some(instance),
            },
            input,
        ))
    }
    pub fn take_tcp(
        &self,
        binding: u32,
        peer: SocketAddr,
        listener: SocketAddr,
    ) -> Option<TcpContext> {
        let state = self.state.as_ref()?;
        let key = (binding, peer.is_ipv4(), peer.port());
        let pending = *state.tcp.lock().ok()?.get(&key)?;
        if pending.created.elapsed() > events::PENDING_LIFETIME {
            return None;
        }
        // Windows may expose the redirected tuple or the original tuple in its
        // owner table. A source port can also be in use on another interface.
        let pid = crate::process_routing::owner::tcp_owner_pid(peer, listener).or_else(|| {
            crate::process_routing::owner::tcp_owner_pid(pending.local, pending.context.destination)
        });
        if pid != Some(pending.context.source_pid) {
            return None;
        }
        // A connection to the listener without the matching owner must not
        // consume the legitimate application's pending redirect.
        let mut entries = state.tcp.lock().ok()?;
        if entries.get(&key)?.endpoint != pending.endpoint {
            return None;
        }
        entries.remove(&key).map(|entry| entry.context)
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        let Some(s) = self.state.take() else { return };
        let _guard = LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
        *s.active.write().unwrap_or_else(|e| e.into_inner()) = false;
        unsafe { (s.api.free)() };
        INSTANCE.write().unwrap_or_else(|e| e.into_inner()).take();
    }
}
impl Reply {
    /// Distinguishes endpoint lifetimes even if the SDK reuses an identifier.
    pub fn generation(&self) -> usize {
        Arc::as_ptr(&self.token) as usize
    }
    pub fn send(&self, bytes: &[u8]) -> io::Result<()> {
        let state = self.state.upgrade().ok_or(io::ErrorKind::NotConnected)?;
        let running = state.active.read().unwrap_or_else(|e| e.into_inner());
        if !*running {
            return Err(io::ErrorKind::NotConnected.into());
        }
        let endpoints = state.endpoints.lock().unwrap_or_else(|e| e.into_inner());
        let valid = endpoints
            .get(&self.endpoint)
            .is_some_and(|ep| Arc::ptr_eq(&ep.token, &self.token));
        if !valid {
            return Err(io::ErrorKind::NotConnected.into());
        }
        let options = self.options.as_ptr();
        let result = unsafe {
            (state.api.udp_recv)(
                self.endpoint,
                self.peer.as_ptr(),
                bytes.as_ptr(),
                bytes.len().try_into().map_err(io::Error::other)?,
                options,
            )
        };
        drop(endpoints);
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "nf_udpPostReceive failed ({result})"
            )))
        }
    }
}
