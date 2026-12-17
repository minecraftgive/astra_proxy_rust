pub mod egress;
pub(crate) mod file_limit;
pub mod mode_config;
pub mod network_recovery;
pub(crate) mod privilege;
pub(crate) use astra_platform::process_routing::owner as process;
pub(crate) mod system_dns;
#[cfg(not(windows))]
#[path = "unix_system_proxy.rs"]
pub mod system_proxy;
#[cfg(windows)]
#[path = "windows_system_proxy.rs"]
pub mod system_proxy;
pub mod transparent;
pub mod tun;
mod tun_fragments;
mod tun_ingress;
#[cfg(not(windows))]
mod unix_network;
#[cfg(windows)]
pub(crate) mod windows_capture;
#[cfg(windows)]
pub mod windows_network;

pub(crate) struct ProcessCapture {
    #[cfg(windows)]
    inner: windows_capture::Capture,
}

impl ProcessCapture {
    pub(crate) async fn open(
        bindings: &std::collections::BTreeMap<String, crate::proxy::session::Binding>,
    ) -> anyhow::Result<Self> {
        #[cfg(windows)]
        {
            Ok(Self {
                inner: windows_capture::Capture::open(bindings).await?,
            })
        }
        #[cfg(not(windows))]
        {
            let _ = bindings;
            Ok(Self {})
        }
    }

    pub(crate) async fn serve(
        self,
        current: crate::runtime::Current,
        sessions: &mut tokio::task::JoinSet<()>,
    ) -> std::io::Result<()> {
        #[cfg(windows)]
        {
            self.inner.serve(current, sessions).await
        }
        #[cfg(not(windows))]
        {
            let _ = (current, sessions);
            std::future::pending::<std::io::Result<()>>().await
        }
    }
}

/// Unix capture helpers must run as the core's user or root. On Windows the
/// private pipe DACL checks the client at connection time.
pub(crate) fn capture_peer_allowed(stream: &astra_platform::platform::LocalStream) -> bool {
    #[cfg(unix)]
    {
        stream
            .peer_cred()
            .is_ok_and(|peer| peer.uid() == 0 || peer.uid() == unsafe { libc::geteuid() })
    }
    #[cfg(windows)]
    {
        let _ = stream;
        true
    }
}

pub(crate) fn system_listener_changed(
    new: &crate::config::ProxyConfig,
    old: &crate::config::ProxyConfig,
) -> bool {
    if cfg!(windows) {
        new.http_listen != old.http_listen
    } else {
        new.socks5_listen != old.socks5_listen
    }
}

pub(crate) fn process_by_pid(pid: u32) -> Option<astra_model::ProcessInfo> {
    if pid == 0 {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        use std::{
            ffi::{c_int, c_void, OsStr},
            os::unix::ffi::OsStrExt,
            path::Path,
        };
        const MAX_PATH_BYTES: usize = 4096;
        extern "C" {
            fn proc_pidpath(pid: c_int, buffer: *mut c_void, buffersize: u32) -> c_int;
        }
        let pid_i32 = i32::try_from(pid).ok()?;
        let mut path_buf = vec![0u8; MAX_PATH_BYTES];
        let len = unsafe {
            proc_pidpath(
                pid_i32,
                path_buf.as_mut_ptr().cast(),
                path_buf.len() as u32,
            )
        };
        if len <= 0 || (len as usize) > path_buf.len() {
            return None;
        }
        let exe = Path::new(OsStr::from_bytes(&path_buf[..len as usize]));
        let path = exe.to_str()?.to_owned();
        let name = exe.file_name()?.to_str()?.to_owned();
        if name.is_empty() || name.len() > 256 || path.len() > 4096 {
            return None;
        }
        return Some(astra_model::ProcessInfo { pid, name, path });
    }
    #[cfg(target_os = "linux")]
    {
        let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
        let cleaned = exe
            .to_str()
            .and_then(|s| s.strip_suffix(" (deleted)"))
            .map(std::path::Path::new)
            .unwrap_or(&exe);
        let path = cleaned.to_str()?.to_owned();
        let name = cleaned.file_name()?.to_str()?.to_owned();
        if name.is_empty() || name.len() > 256 || path.len() > 4096 {
            return None;
        }
        return Some(astra_model::ProcessInfo { pid, name, path });
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        astra_platform::process_routing::running_processes()
            .into_iter()
            .find(|p| p.pid == pid)
    }
}

pub(crate) async fn process_info_by_pid(pid: u32) -> Option<astra_model::ProcessInfo> {
    tokio::task::spawn_blocking(move || process_by_pid(pid))
        .await
        .ok()
        .flatten()
}

#[cfg(target_os = "macos")]
pub(crate) mod macos_helper_daemon;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) mod unix_elevated;
/// Perform privileged hand-offs before starting worker threads.
pub fn entry() -> anyhow::Result<()> {
    // Metadata must not initialize routing, privileges, profiles or workers.
    if std::env::args().nth(1).as_deref() == Some("--program-info") {
        use astra_platform::program_info::ProgramInfo;
        let info = ProgramInfo::collect(astra_platform::build_info!(), vec![]);
        println!("{}", serde_json::to_string(&info)?);
        return Ok(());
    }
    if let Some(result) = network_recovery::entry() {
        return result;
    }
    #[cfg(target_os = "macos")]
    if let Some(result) = macos_helper_daemon::entry() {
        return result;
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let Some(result) = unix_elevated::entry() {
        return result;
    }
    let result = {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(std::thread::available_parallelism().map_or(1, |n| n.get().min(4)))
            .max_blocking_threads(32)
            .enable_all()
            .build()?;
        runtime.block_on(crate::run())
    };
    network_recovery::finish(result)
}
