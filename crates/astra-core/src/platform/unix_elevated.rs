//! The sudo-launched half of the Unix TUN hand-off.
//!
//! This runs before any Tokio runtime or worker thread exists: the process
//! forks, the parent reports success to sudo only after the child has
//! established the hand-off (and, on Linux, dropped to the invoking user),
//! and the child keeps the hand-off socket as a lifeline.
//!
//! Linux drops to the invoking user and keeps only the capabilities TUN needs.
//! macOS has no capability model: a utun device and its routes require a live
//! root process, so this core stays root for its lifetime and is confined by
//! its relationship with the manager (ticket, kernel peer-uid checks,
//! configuration digest, and explicit authenticated lifecycle commands).
use anyhow::{bail, Context, Result};
use astra_platform::unix_handoff::{
    self, ChildMessage, Commit, Handoff, Hello, LifelineCommand, Prepared, PROTOCOL_VERSION,
};
use std::{
    ffi::CString,
    fs::{File, OpenOptions},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    time::Duration,
};

/// How long a stop request may take beyond the configured drain before the
/// lifeline thread ends the process itself.
const STOP_GRACE: Duration = Duration::from_secs(10);

#[cfg(target_os = "linux")]
const CAP_NET_BIND_SERVICE: u32 = 10;
#[cfg(target_os = "linux")]
const CAP_NET_ADMIN: u32 = 12;
#[cfg(target_os = "linux")]
const CAP_NET_RAW: u32 = 13;
#[cfg(target_os = "linux")]
const _LINUX_CAPABILITY_VERSION_3: u32 = 0x2008_0522;

#[cfg(target_os = "linux")]
#[repr(C)]
struct CapHeader {
    version: u32,
    pid: i32,
}

#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Clone, Copy)]
struct CapData {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

/// Returns `Some` only when this process was launched for a hand-off; the
/// normal path must still construct its Tokio runtime in `main`.
pub fn entry() -> Option<Result<()>> {
    let (socket, ticket, owner) = match parse_args(std::env::args_os().skip(1))? {
        Ok(parsed) => parsed,
        Err(error) => return Some(Err(error)),
    };
    Some(run(socket, ticket, owner))
}

fn parse_args<I>(args: I) -> Option<Result<(PathBuf, String, Option<(u32, u32)>)>>
where
    I: IntoIterator<Item = std::ffi::OsString>,
{
    let mut args = args.into_iter();
    if args.next()? != "--unix-elevated" {
        return None;
    }
    Some((|| {
        let socket = PathBuf::from(args.next().context("expected hand-off socket")?);
        let ticket = args
            .next()
            .context("expected hand-off ticket")?
            .into_string()
            .map_err(|_| anyhow::anyhow!("hand-off ticket must be UTF-8"))?;
        #[cfg(target_os = "macos")]
        let mut owner = None;
        #[cfg(not(target_os = "macos"))]
        let owner = None;

        #[cfg(target_os = "macos")]
        while let Some(flag) = args.next() {
            if flag == "--owner" && owner.is_none() {
                let raw = args
                    .next()
                    .context("expected --owner <uid>:<gid>")?
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("--owner must be UTF-8"))?;
                owner = Some(parse_owner(&raw)?);
            } else {
                bail!("unexpected hand-off argument");
            }
        }
        #[cfg(not(target_os = "macos"))]
        anyhow::ensure!(args.next().is_none(), "unexpected hand-off argument");

        Ok((socket, ticket, owner))
    })())
}

#[cfg(target_os = "macos")]
fn parse_owner(raw: &str) -> Result<(u32, u32)> {
    let (uid, gid) = raw
        .split_once(':')
        .context("invalid --owner; expected <uid>:<gid>")?;
    let uid: u32 = uid.parse().context("invalid --owner uid")?;
    let gid: u32 = gid.parse().context("invalid --owner gid")?;
    Ok((uid, gid))
}

#[cfg(target_os = "macos")]
pub(crate) fn elevated_owner_uid() -> Result<Option<u32>> {
    elevated_owner_uid_from(
        unsafe { libc::geteuid() },
        optional_env("ASTRA_ELEVATED_OWNER"),
    )
}

#[cfg(target_os = "macos")]
fn elevated_owner_uid_from(euid: u32, raw: Result<Option<String>>) -> Result<Option<u32>> {
    if euid != 0 {
        return Ok(None);
    }
    let Some(raw) = raw? else {
        return Ok(None);
    };
    let (uid, _gid) = parse_owner(&raw).context("invalid ASTRA_ELEVATED_OWNER")?;
    anyhow::ensure!(uid != 0, "Refusing to hand off to uid 0");
    Ok(Some(uid))
}

fn run(socket: PathBuf, ticket: String, explicit_owner: Option<(u32, u32)>) -> Result<()> {
    anyhow::ensure!(
        unsafe { libc::geteuid() } == 0,
        "The elevated core must be started with sudo"
    );
    let sudo_uid = optional_env("SUDO_UID")?;
    let sudo_gid = optional_env("SUDO_GID")?;
    let (uid, gid) = resolve_owner(sudo_uid.as_deref(), sudo_gid.as_deref(), explicit_owner)?;
    #[cfg(target_os = "macos")]
    normalize_root_credentials()?;
    let pipes = status_pipe()?;
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        bail!("fork: {}", std::io::Error::last_os_error());
    }
    if pid > 0 {
        parent(pipes[0], pipes[1]);
    }
    child(socket, ticket, uid, gid, pipes[0], pipes[1]);
}

#[cfg(target_os = "macos")]
fn normalize_root_credentials() -> Result<()> {
    unsafe {
        anyhow::ensure!(
            libc::setgid(0) == 0,
            "setgid(0): {}",
            std::io::Error::last_os_error()
        );
        anyhow::ensure!(
            libc::setuid(0) == 0,
            "setuid(0): {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(())
}

fn parent(read_fd: i32, write_fd: i32) -> ! {
    unsafe {
        libc::close(write_fd);
    }
    let mut status = 1u8;
    loop {
        let read = unsafe { libc::read(read_fd, (&mut status as *mut u8).cast(), 1) };
        if read == 1 || read == 0 {
            break;
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            break;
        }
    }
    unsafe {
        libc::close(read_fd);
        libc::_exit(if status == 0 { 0 } else { 1 });
    }
}

fn child(socket: PathBuf, ticket: String, uid: u32, gid: u32, read_fd: i32, status_fd: i32) -> ! {
    unsafe {
        libc::close(read_fd);
    }
    match child_main(socket, ticket, uid, gid, status_fd) {
        Ok(()) => unsafe { libc::_exit(0) },
        Err(error) => {
            report_status(status_fd, 1);
            eprintln!("Astra TUN elevation failed: {error:#}");
            unsafe { libc::_exit(1) }
        }
    }
}

fn child_main(
    socket_path: PathBuf,
    ticket: String,
    uid: u32,
    gid: u32,
    status_fd: i32,
) -> Result<()> {
    // The exec'd process may already be a process-group leader, which makes
    // setsid fail with EPERM; a new session is only a convenience here.
    unsafe {
        libc::setsid();
    }
    // Never leave a privileged process attached to the terminal that answered
    // the sudo prompt.
    if let Ok(null) = OpenOptions::new().read(true).write(true).open("/dev/null") {
        unsafe {
            libc::dup2(null.as_raw_fd(), libc::STDIN_FILENO);
        }
    }
    let mut stream = UnixStream::connect(&socket_path)
        .with_context(|| format!("connect to {}", socket_path.display()))?;
    stream.set_read_timeout(Some(Duration::from_secs(60)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let peer = unix_handoff::peer_credentials(stream.as_raw_fd())
        .context("read hand-off peer credentials")?;
    anyhow::ensure!(
        peer.uid == uid && peer.pid > 0,
        "Hand-off endpoint is not the expected manager"
    );
    unix_handoff::send_sync(
        &mut stream,
        &Hello {
            version: PROTOCOL_VERSION,
            ticket,
        },
    )?;
    let handoff: Handoff = unix_handoff::receive_sync(&mut stream)
        .context("read hand-off parameters from the manager")?;
    anyhow::ensure!(
        handoff.version == PROTOCOL_VERSION,
        "hand-off protocol version mismatch"
    );
    anyhow::ensure!(
        handoff.uid == uid && handoff.gid == gid,
        "hand-off target user does not match sudo"
    );

    #[cfg(target_os = "linux")]
    drop_privileges(uid, gid)?;
    #[cfg(target_os = "macos")]
    {
        // macOS cannot drop this process to the user without losing the utun
        // device and route ownership it needs for its whole lifetime.
        anyhow::ensure!(
            unsafe { libc::getuid() } == 0
                && unsafe { libc::geteuid() } == 0
                && unsafe { libc::getgid() } == 0
                && unsafe { libc::getegid() } == 0,
            "The elevated core must run as root on macOS"
        );
        // Files this root process creates (control socket, caches, logs) live
        // in the user's state directory; hand them back to the invoking user.
        std::env::set_var("ASTRA_ELEVATED_OWNER", format!("{uid}:{gid}"));
    }
    unsafe {
        libc::umask(0o077);
    }
    // Every path below comes from the manager, i.e. from the user. On macOS
    // this process is root, so each one is pinned to a directory the user
    // already owns rather than trusted as given.
    let runtime_dir = user_directory(&handoff.runtime_dir, uid, true)
        .context("validate the runtime directory")?;
    user_directory(
        handoff
            .control
            .parent()
            .context("control socket has no directory")?,
        uid,
        false,
    )
    .context("validate the control socket directory")?;
    std::env::set_current_dir(&handoff.cwd)?;
    std::env::set_var("ASTRA_CONTROL_SOCKET", &handoff.control);
    std::env::set_var("ASTRA_LOG_LEVEL", &handoff.log_level);
    std::env::set_var("ASTRA_RUNTIME_DIR", &runtime_dir);
    std::env::set_var(
        "ASTRA_SERVICE_OWNER",
        serde_json::to_string(&handoff.service_owner)?,
    );
    // The elevated core turns TUN on for this process only; the switch is not
    // persisted, so a later unprivileged restart does not fail trying to
    // create a TUN device it cannot own.
    crate::ELEVATED_TUN.store(true, std::sync::atomic::Ordering::SeqCst);

    let app = load_elevated_app(&handoff.config, uid, Some(handoff.digest))
        .context("validate the configuration as the user")?;

    let log = open_user_log(&handoff.log, uid)
        .with_context(|| format!("open {}", handoff.log.display()))?;
    #[cfg(target_os = "macos")]
    unsafe {
        // A log created here would otherwise be root-owned and unreadable to
        // the manager's log view and later log rotation.
        anyhow::ensure!(
            libc::fchown(log.as_raw_fd(), uid, gid) == 0,
            "hand the core log to the invoking user: {}",
            std::io::Error::last_os_error()
        );
        anyhow::ensure!(
            libc::fchmod(log.as_raw_fd(), 0o600) == 0,
            "make the core log private: {}",
            std::io::Error::last_os_error()
        );
    }
    unsafe {
        libc::dup2(log.as_raw_fd(), libc::STDOUT_FILENO);
        libc::dup2(log.as_raw_fd(), libc::STDERR_FILENO);
    }
    drop(log);

    let prepared = Prepared {
        version: PROTOCOL_VERSION,
        pid: std::process::id(),
        uid: unsafe { libc::getuid() },
        gid: unsafe { libc::getgid() },
        euid: unsafe { libc::geteuid() },
        digest: handoff.digest,
    };
    #[cfg(target_os = "linux")]
    {
        anyhow::ensure!(
            prepared.euid == uid && prepared.uid == uid,
            "privilege drop did not take effect"
        );
        anyhow::ensure!(
            prepared.gid == gid,
            "privilege drop did not change the group"
        );
    }
    #[cfg(target_os = "macos")]
    anyhow::ensure!(
        prepared.euid == 0 && prepared.uid == 0 && prepared.gid == 0,
        "the elevated core did not retain root"
    );
    unix_handoff::send_sync(&mut stream, &ChildMessage::Prepared(prepared))?;
    report_status(status_fd, 0);

    stream.set_read_timeout(Some(Duration::from_secs(180)))?;
    let commit: Commit = unix_handoff::receive_sync(&mut stream)
        .context("the manager did not commit the elevated core")?;
    anyhow::ensure!(
        commit.version == PROTOCOL_VERSION && commit.digest == handoff.digest,
        "hand-off commit mismatch"
    );
    stream.set_read_timeout(None)?;

    let _log = astra_platform::logging::init()?;
    let grace = Duration::from_secs(app.config.shutdown_timeout_secs) + STOP_GRACE;
    let stop = watch_lifeline(stream, grace)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(std::thread::available_parallelism().map_or(1, |n| n.get().min(4)))
        .max_blocking_threads(32)
        .enable_all()
        .build()?;
    let result = runtime.block_on(crate::proxy::runtime::run_with_lifeline(
        handoff.config,
        app,
        stop,
    ));
    drop(runtime);
    super::network_recovery::finish(result)
}

/// The manager cannot signal a root core, and a wedged runtime cannot be
/// trusted to notice its lifeline. A dedicated thread therefore owns it:
/// `Forced` ends the process at once; `Graceful` requests a normal stop.
/// EOF or a malformed frame detaches the manager without stopping a committed
/// healthy service. A graceful request still ends the process
/// after `grace` if that stop hangs.
fn watch_lifeline(
    mut stream: UnixStream,
    grace: Duration,
) -> Result<tokio::sync::oneshot::Receiver<()>> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("astra-lifeline".into())
        .spawn(move || {
            let command = unix_handoff::receive_sync::<LifelineCommand>(&mut stream);
            if matches!(command, Ok(LifelineCommand::Forced)) {
                eprintln!("manager forced the elevated core to stop");
                unsafe { libc::_exit(1) }
            }
            if !matches!(command, Ok(LifelineCommand::Graceful)) {
                tracing::warn!("manager lifecycle connection closed; core remains available for authenticated reattachment");
                return;
            }
            let _ = sender.send(());
            std::thread::sleep(grace);
            eprintln!("elevated core did not stop within {grace:?}; exiting");
            unsafe { libc::_exit(1) }
        })
        .context("start the lifeline thread")?;
    Ok(receiver)
}

/// Open `path` as a directory that `uid` owns and that nobody else can
/// write, without following a final symbolic link. With `canonical`, the
/// path must also contain no symbolic links at all, because it is exported
/// for later use by path rather than by descriptor.
pub(crate) fn user_directory(path: &Path, uid: u32, canonical: bool) -> Result<PathBuf> {
    anyhow::ensure!(path.is_absolute(), "{} is not absolute", path.display());
    let directory = open_nofollow(path, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
    let metadata = directory.metadata()?;
    anyhow::ensure!(
        metadata.is_dir() && metadata.uid() == uid && metadata.mode() & 0o022 == 0,
        "{} must be a directory owned by uid {uid} and writable only by it",
        path.display()
    );
    if canonical {
        anyhow::ensure!(
            std::fs::canonicalize(path)? == path,
            "{} must not contain symbolic links",
            path.display()
        );
    }
    Ok(path.to_owned())
}

/// Open the core log for appending inside a directory the user owns. The
/// file is opened relative to that directory's descriptor and never through a
/// symbolic link, and an existing file must be a single-link regular file
/// that the user (or an earlier run of this core) owns, so a root core cannot
/// be pointed at a protected file.
fn open_user_log(path: &Path, uid: u32) -> Result<File> {
    let parent = path.parent().context("log path has no directory")?;
    let name = path.file_name().context("log path has no file name")?;
    user_directory(parent, uid, false)?;
    let directory = open_nofollow(parent, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
    let name = CString::new(name.as_bytes())?;
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_WRONLY
                | libc::O_APPEND
                | libc::O_CREAT
                | libc::O_NOFOLLOW
                | libc::O_NONBLOCK
                | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    anyhow::ensure!(fd >= 0, "{}", std::io::Error::last_os_error());
    let file = unsafe { File::from_raw_fd(fd) };
    let metadata = file.metadata()?;
    anyhow::ensure!(
        metadata.is_file()
            && metadata.nlink() == 1
            && (metadata.uid() == uid || metadata.uid() == 0),
        "{} is not a private log file of uid {uid}",
        path.display()
    );
    Ok(file)
}

fn open_nofollow_io(path: &Path, flags: i32, mode: libc::c_uint) -> std::io::Result<File> {
    let text = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "interior NUL byte"))?;
    let fd = unsafe {
        libc::open(
            text.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            mode,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn open_nofollow(path: &Path, flags: i32, mode: libc::c_uint) -> Result<File> {
    open_nofollow_io(path, flags, mode)
        .with_context(|| format!("open {}", path.display()))
}

fn report_status(fd: i32, value: u8) {
    unsafe {
        let _ = libc::write(fd, (&value as *const u8).cast(), 1);
        libc::close(fd);
    }
}

fn optional_env(name: &str) -> Result<Option<String>> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => bail!("{name} is invalid"),
    }
}

fn parse_id(name: &str, text: Option<&str>) -> Result<u32> {
    let text = text.with_context(|| format!("{name} is missing; run through sudo"))?;
    text.parse().with_context(|| format!("{name} is invalid"))
}

fn resolve_owner(
    sudo_uid: Option<&str>,
    sudo_gid: Option<&str>,
    explicit_owner: Option<(u32, u32)>,
) -> Result<(u32, u32)> {
    let (uid, gid) = if sudo_uid.is_some() || sudo_gid.is_some() {
        let uid = parse_id("SUDO_UID", sudo_uid)?;
        let gid = parse_id("SUDO_GID", sudo_gid)?;
        if let Some(explicit) = explicit_owner {
            anyhow::ensure!((uid, gid) == explicit, "--owner does not match sudo user");
        }
        (uid, gid)
    } else {
        #[cfg(target_os = "macos")]
        if let Some(explicit) = explicit_owner {
            explicit
        } else {
            bail!("SUDO_UID is missing; run through sudo or pass --owner <uid>:<gid>");
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = explicit_owner;
            bail!("SUDO_UID is missing; run through sudo");
        }
    };
    anyhow::ensure!(uid != 0, "Refusing to hand off to uid 0");
    Ok((uid, gid))
}

fn read_limited_from_file(path: &Path, file: File, uid: u32, limit: usize, label: &str) -> Result<String> {
    use std::io::Read;
    let metadata = file.metadata()?;
    // On macOS this reads as root; only the user's own regular file may be read.
    anyhow::ensure!(
        metadata.is_file() && metadata.uid() == uid,
        "{} is not a {label} file owned by uid {uid}",
        path.display()
    );
    let mut text = String::new();
    file.take(limit as u64 + 1).read_to_string(&mut text)?;
    anyhow::ensure!(
        text.len() <= limit,
        "{label} {} exceeds {} bytes",
        path.display(),
        limit
    );
    Ok(text)
}

pub(crate) fn read_limited(path: &Path, uid: u32, limit: usize, label: &str) -> Result<String> {
    let file = open_nofollow(path, libc::O_RDONLY | libc::O_NONBLOCK, 0)?;
    read_limited_from_file(path, file, uid, limit, label)
}

pub(crate) fn read_optional_limited(
    path: &Path,
    uid: u32,
    limit: usize,
    label: &str,
) -> Result<Option<String>> {
    match open_nofollow_io(path, libc::O_RDONLY | libc::O_NONBLOCK, 0) {
        Ok(file) => read_limited_from_file(path, file, uid, limit, label).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("open {}", path.display())),
    }
}

fn verify_user_file_ownership(path: &Path, uid: u32, label: &str) -> Result<()> {
    let parent = path
        .parent()
        .with_context(|| format!("{label} path {} has no parent directory", path.display()))?;
    user_directory(parent, uid, false)
        .with_context(|| format!("validate {label} directory {}", parent.display()))?;
    let file = open_nofollow(path, libc::O_RDONLY | libc::O_NONBLOCK, 0)?;
    let metadata = file.metadata()?;
    anyhow::ensure!(
        metadata.is_file() && metadata.uid() == uid,
        "{} is not a {label} file owned by uid {uid}",
        path.display()
    );
    Ok(())
}

fn verify_outbounds_ca_files(
    outbounds: &[crate::config::OutboundConfig],
    base_dir: &Path,
    uid: u32,
) -> Result<()> {
    for outbound in outbounds {
        let mut resolved = outbound.clone();
        resolved.resolve_relative_paths(base_dir);
        if let crate::config::OutboundConfig::Native { config, .. } = &resolved {
            if let Some(ca_file) = config
                .tls
                .as_ref()
                .and_then(|tls| tls.ca_file.as_deref())
                .filter(|ca| !ca.trim().is_empty())
            {
                verify_user_file_ownership(Path::new(ca_file), uid, "tls.ca_file")?;
            }
        }
    }
    Ok(())
}

pub(crate) fn load_elevated_app(
    config_path: &Path,
    uid: u32,
    expected_digest: Option<u64>,
) -> Result<crate::App> {
    use astra_model::config::{
        nodes::{nodes_path_for, validate_nodes_text},
        routing::routing_path_for,
        DOCUMENT_LIMIT, NODES_DOCUMENT_LIMIT,
    };
    use astra_model::control::ConfigFileSnapshot;

    let core_dir = config_path
        .parent()
        .context("configuration path has no parent directory")?;
    user_directory(core_dir, uid, false).context("validate configuration directory")?;
    let core_text = read_limited(config_path, uid, DOCUMENT_LIMIT, "configuration")?;
    let (effective, _) = astra_platform::config_migration::core_for_host(&core_text)?;
    let config: crate::config::ProxyConfig = toml::from_str(&effective)?;
    config.validate_local()?;

    let companion_path = nodes_path_for(config_path);
    let companion_norm = crate::normalize_path_for_match(&companion_path);
    let mut node_snapshots = Vec::with_capacity(config.node_files.len() + 1);
    let mut seen_canonical = std::collections::HashSet::with_capacity(config.node_files.len());

    for entry in &config.node_files {
        let resolved = astra_model::config::resolve(core_dir, entry);
        let resolved_parent = resolved
            .parent()
            .with_context(|| format!("node file {} has no parent directory", resolved.display()))?;
        if crate::normalize_path_for_match(resolved_parent)
            != crate::normalize_path_for_match(core_dir)
        {
            user_directory(resolved_parent, uid, false).with_context(|| {
                format!(
                    "validate external node_files directory {}",
                    resolved_parent.display()
                )
            })?;
        }
        let text = read_limited(&resolved, uid, NODES_DOCUMENT_LIMIT, "node file")?;
        let canonical = std::fs::canonicalize(&resolved)
            .with_context(|| format!("canonicalize node file {}", resolved.display()))?;
        let canonical_parent = canonical
            .parent()
            .with_context(|| format!("node file {} has no parent directory", canonical.display()))?;
        user_directory(canonical_parent, uid, false).with_context(|| {
            format!(
                "validate node_files directory {}",
                canonical_parent.display()
            )
        })?;
        anyhow::ensure!(
            canonical != companion_norm,
            "companion .nodes.toml is loaded automatically; remove it from node_files: {entry}"
        );
        anyhow::ensure!(
            seen_canonical.insert(canonical.clone()),
            "duplicate node_files path: {}",
            canonical.display()
        );
        let parsed = validate_nodes_text(&text)
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("validate node file {}", canonical.display()))?;
        verify_outbounds_ca_files(&parsed.outbounds, canonical_parent, uid)?;
        node_snapshots.push(ConfigFileSnapshot {
            path: canonical,
            text,
        });
    }

    if let Some(text) =
        read_optional_limited(&companion_path, uid, NODES_DOCUMENT_LIMIT, "companion nodes")?
    {
        let canonical = std::fs::canonicalize(&companion_path).unwrap_or(companion_path);
        let parsed = validate_nodes_text(&text)
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("validate companion nodes {}", canonical.display()))?;
        verify_outbounds_ca_files(&parsed.outbounds, core_dir, uid)?;
        node_snapshots.push(ConfigFileSnapshot {
            path: canonical,
            text,
        });
    }

    verify_outbounds_ca_files(&config.outbounds, core_dir, uid)?;

    let routing_text = if config.needs_routing() {
        let routing_path = routing_path_for(config_path);
        Some(read_limited(
            &routing_path,
            uid,
            DOCUMENT_LIMIT,
            "routing configuration",
        )?)
    } else {
        None
    };

    if let Some(expected) = expected_digest {
        let actual = astra_ipc::control::bundle_config_digest(
            &core_text,
            &node_snapshots,
            routing_text.as_deref(),
        );
        anyhow::ensure!(actual == expected, "Configuration changed while enabling TUN");
    }

    crate::App::from_bundle(
        config_path,
        core_text,
        crate::NodeOverrides::Snapshots(node_snapshots),
        crate::RoutingOverride::Text(routing_text),
        None,
    )
}

/// The parent reports to sudo through this pipe only after the child is ready
/// or has failed; it must not survive into helper processes.
fn status_pipe() -> Result<[i32; 2]> {
    let mut pipes = [0i32; 2];
    anyhow::ensure!(
        unsafe { libc::pipe(pipes.as_mut_ptr()) } == 0,
        "create hand-off status pipe: {}",
        std::io::Error::last_os_error()
    );
    for fd in pipes {
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
            let error = std::io::Error::last_os_error();
            unsafe {
                libc::close(pipes[0]);
                libc::close(pipes[1]);
            }
            return Err(error).context("mark the hand-off status pipe close-on-exec");
        }
    }
    Ok(pipes)
}

#[cfg(target_os = "linux")]
fn capset(effective: u64, permitted: u64, inheritable: u64) -> Result<()> {
    let header = CapHeader {
        version: _LINUX_CAPABILITY_VERSION_3,
        pid: 0,
    };
    let data = [
        CapData {
            effective: effective as u32,
            permitted: permitted as u32,
            inheritable: inheritable as u32,
        },
        CapData {
            effective: (effective >> 32) as u32,
            permitted: (permitted >> 32) as u32,
            inheritable: (inheritable >> 32) as u32,
        },
    ];
    let result = unsafe { libc::syscall(libc::SYS_capset, &header, data.as_ptr()) };
    anyhow::ensure!(result == 0, "capset: {}", std::io::Error::last_os_error());
    Ok(())
}

#[cfg(target_os = "linux")]
fn has_net_admin() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("CapEff:\t"))
                .and_then(|hex| u64::from_str_radix(hex.trim(), 16).ok())
        })
        .is_some_and(|caps| caps & (1 << CAP_NET_ADMIN) != 0)
}

/// Drop to the invoking user while retaining only the capabilities needed to
/// create the TUN device, install routes, and bind privileged ports. The
/// ambient set survives `execve` for the `ip` helper as well.
#[cfg(target_os = "linux")]
fn drop_privileges(uid: u32, gid: u32) -> Result<()> {
    let mask = (1u64 << CAP_NET_BIND_SERVICE) | (1u64 << CAP_NET_ADMIN) | (1u64 << CAP_NET_RAW);
    unsafe {
        anyhow::ensure!(
            libc::prctl(libc::PR_SET_KEEPCAPS, 1 as libc::c_ulong, 0, 0, 0) == 0,
            "PR_SET_KEEPCAPS: {}",
            std::io::Error::last_os_error()
        );
        anyhow::ensure!(
            libc::setgroups(0, std::ptr::null()) == 0,
            "setgroups: {}",
            std::io::Error::last_os_error()
        );
        anyhow::ensure!(
            libc::setresgid(gid, gid, gid) == 0,
            "setresgid: {}",
            std::io::Error::last_os_error()
        );
        anyhow::ensure!(
            libc::setresuid(uid, uid, uid) == 0,
            "setresuid: {}",
            std::io::Error::last_os_error()
        );
    }
    capset(mask, mask, mask)?;
    for capability in [CAP_NET_BIND_SERVICE, CAP_NET_ADMIN, CAP_NET_RAW] {
        let result = unsafe {
            libc::prctl(
                libc::PR_CAP_AMBIENT,
                libc::PR_CAP_AMBIENT_RAISE as libc::c_ulong,
                capability as libc::c_ulong,
                0,
                0,
            )
        };
        anyhow::ensure!(
            result == 0,
            "raise ambient capability {capability}: {}",
            std::io::Error::last_os_error()
        );
    }
    unsafe {
        anyhow::ensure!(
            libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1 as libc::c_ulong, 0, 0, 0) == 0,
            "PR_SET_NO_NEW_PRIVS: {}",
            std::io::Error::last_os_error()
        );
        anyhow::ensure!(
            libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) == 0,
            "PR_SET_DUMPABLE: {}",
            std::io::Error::last_os_error()
        );
    }
    anyhow::ensure!(has_net_admin(), "CAP_NET_ADMIN was not retained");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn os_args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn parse_args_ignores_normal_invocation() {
        assert!(parse_args(os_args(&[])).is_none());
        assert!(parse_args(os_args(&["/tmp/config.toml"])).is_none());
    }

    #[test]
    fn parse_args_accepts_standard_handoff() {
        let (socket, ticket, owner) =
            parse_args(os_args(&["--unix-elevated", "/tmp/a.sock", "t123"]))
                .unwrap()
                .unwrap();
        assert_eq!(socket, PathBuf::from("/tmp/a.sock"));
        assert_eq!(ticket, "t123");
        assert_eq!(owner, None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn parse_args_accepts_owner_on_macos() {
        let (socket, ticket, owner) = parse_args(os_args(&[
            "--unix-elevated",
            "/tmp/a.sock",
            "t123",
            "--owner",
            "502:20",
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(socket, PathBuf::from("/tmp/a.sock"));
        assert_eq!(ticket, "t123");
        assert_eq!(owner, Some((502, 20)));
    }

    #[test]
    fn parse_args_rejects_invalid_trailing_and_owner_formats() {
        for bad in [
            vec!["--unix-elevated", "/tmp/a.sock", "t123", "--owner"],
            vec!["--unix-elevated", "/tmp/a.sock", "t123", "--owner", "502"],
            vec![
                "--unix-elevated",
                "/tmp/a.sock",
                "t123",
                "--owner",
                "502:20:1",
            ],
            vec!["--unix-elevated", "/tmp/a.sock", "t123", "--owner", "abc:20"],
            vec!["--unix-elevated", "/tmp/a.sock", "t123", "extra"],
            vec![
                "--unix-elevated",
                "/tmp/a.sock",
                "t123",
                "--owner",
                "502:20",
                "--owner",
                "502:20",
            ],
        ] {
            assert!(
                parse_args(os_args(&bad)).unwrap().is_err(),
                "expected error for {bad:?}"
            );
        }
    }

    #[test]
    fn resolve_owner_handles_sudo_and_explicit_owner() {
        assert_eq!(
            resolve_owner(Some("502"), Some("20"), None).unwrap(),
            (502, 20)
        );
        assert_eq!(
            resolve_owner(Some("502"), Some("20"), Some((502, 20))).unwrap(),
            (502, 20)
        );
        assert!(resolve_owner(Some("502"), Some("20"), Some((501, 20))).is_err());
        assert!(resolve_owner(Some("502"), None, Some((502, 20))).is_err());
        assert!(resolve_owner(None, Some("20"), Some((502, 20))).is_err());
        assert!(resolve_owner(None, None, None).is_err());
        assert!(resolve_owner(Some("0"), Some("0"), None).is_err());
        assert!(resolve_owner(None, None, Some((0, 0))).is_err());

        #[cfg(target_os = "macos")]
        assert_eq!(resolve_owner(None, None, Some((502, 20))).unwrap(), (502, 20));
        #[cfg(not(target_os = "macos"))]
        assert!(resolve_owner(None, None, Some((502, 20))).is_err());
    }

    #[test]
    fn load_elevated_app_verifies_bundle_ownership_symlinks_ca_file_and_digest() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let uid = unsafe { libc::geteuid() };
        let dir = tempfile::tempdir().unwrap();
        let profile_dir = dir.path().join("profile");
        let ext_dir = dir.path().join("ext");
        std::fs::create_dir(&profile_dir).unwrap();
        std::fs::create_dir(&ext_dir).unwrap();
        std::fs::set_permissions(&profile_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&ext_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        let ca_path = ext_dir.join("ca.pem");
        let cert = rcgen::generate_simple_self_signed(["example.com".to_owned()]).unwrap();
        std::fs::write(&ca_path, cert.cert.pem()).unwrap();

        let ext_path = ext_dir.join("shared.toml");
        let ext_text = r#"[[outbounds]]
tag = 'ext-tls'
kind = 'native'
[outbounds.config]
protocol = 'vless'
server = '127.0.0.1'
port = 443
uuid = '11111111-1111-1111-1111-111111111111'
[outbounds.config.tls]
server_name = 'example.com'
ca_file = 'ca.pem'
"#;
        std::fs::write(&ext_path, ext_text).unwrap();

        let core_path = profile_dir.join("core.toml");
        let companion_path = astra_model::config::nodes::nodes_path_for(&core_path);
        let routing_path = astra_model::config::routing::routing_path_for(&core_path);

        let core_text = "socks5_listen = '127.0.0.1:1080'\nnode_files = ['../ext/shared.toml']\n";
        let companion_text =
            "[[outbounds]]\ntag = 'comp'\nkind = 'socks5'\nserver = '127.0.0.1:1081'\n";
        let routing_text = "default_action = 'proxy:ext-tls'\n";

        std::fs::write(&core_path, core_text).unwrap();
        std::fs::write(&companion_path, companion_text).unwrap();
        std::fs::write(&routing_path, routing_text).unwrap();

        let digest = astra_ipc::control::bundle_config_digest(
            core_text,
            &[
                astra_model::control::ConfigFileSnapshot {
                    path: std::fs::canonicalize(&ext_path).unwrap(),
                    text: ext_text.into(),
                },
                astra_model::control::ConfigFileSnapshot {
                    path: std::fs::canonicalize(&companion_path).unwrap(),
                    text: companion_text.into(),
                },
            ],
            Some(routing_text),
        );

        let app = load_elevated_app(&core_path, uid, Some(digest)).unwrap();
        assert!(app.outbounds.contains_key("ext-tls"));
        assert!(app.outbounds.contains_key("comp"));

        // Digest mismatch must fail.
        assert!(load_elevated_app(&core_path, uid, Some(digest ^ 1)).is_err());

        // Wrong owner uid must fail.
        assert!(load_elevated_app(&core_path, uid.wrapping_add(1), Some(digest)).is_err());

        // Group/world-writable external directory must fail.
        std::fs::set_permissions(&ext_dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(load_elevated_app(&core_path, uid, Some(digest)).is_err());
        std::fs::set_permissions(&ext_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        // Symlinked companion .nodes.toml must be rejected by O_NOFOLLOW.
        let sym_target = ext_dir.join("real.nodes.toml");
        std::fs::rename(&companion_path, &sym_target).unwrap();
        symlink(&sym_target, &companion_path).unwrap();
        assert!(load_elevated_app(&core_path, uid, Some(digest)).is_err());
        std::fs::remove_file(&companion_path).unwrap();
        std::fs::rename(&sym_target, &companion_path).unwrap();

        // Symlinked tls.ca_file must be rejected by O_NOFOLLOW.
        let real_ca = ext_dir.join("real-ca.pem");
        std::fs::rename(&ca_path, &real_ca).unwrap();
        symlink(&real_ca, &ca_path).unwrap();
        assert!(load_elevated_app(&core_path, uid, Some(digest)).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn elevated_owner_uid_parses_valid_owner_and_fails_closed_on_malformed() {
        assert_eq!(elevated_owner_uid_from(0, Ok(None)).unwrap(), None);
        assert_eq!(
            elevated_owner_uid_from(0, Ok(Some("502:20".into()))).unwrap(),
            Some(502)
        );
        assert_eq!(
            elevated_owner_uid_from(502, Ok(Some("bad".into()))).unwrap(),
            None
        );
        assert!(elevated_owner_uid_from(0, Ok(Some("bad".into()))).is_err());
        assert!(elevated_owner_uid_from(0, Ok(Some("0:0".into()))).is_err());
        assert!(elevated_owner_uid_from(0, Err(anyhow::anyhow!("invalid env"))).is_err());
    }
}
