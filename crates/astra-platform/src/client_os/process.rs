//! OS-specific process, signal, and filesystem helpers used by frontends.
use anyhow::{Context, Result};
use std::{
    path::Path,
    process::Command,
};

pub fn configure_manager_background(command: &mut Command, silent: bool) {
    #[cfg(unix)]
    if silent {
        use std::os::unix::process::CommandExt;
        // Do not also call background_command/process_group(0): making the
        // child a group leader before setsid would make setsid fail with EPERM.
        // SAFETY: setsid is async-signal-safe and this callback does no allocation.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        return;
    }
    #[cfg(not(unix))]
    let _ = silent;
    crate::platform::background_command(command, true);
}

#[cfg(unix)]
pub fn exec_restart(command: &mut Command) -> Result<()> {
    use std::os::unix::process::CommandExt;
    Err(command.exec()).context("Restart the updated interface")
}

#[cfg(unix)]
pub struct IgnoreInterrupt(libc::sighandler_t);
#[cfg(unix)]
impl IgnoreInterrupt {
    pub fn install() -> Self {
        Self(unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) })
    }
}
#[cfg(unix)]
impl Drop for IgnoreInterrupt {
    fn drop(&mut self) {
        unsafe {
            libc::signal(libc::SIGINT, self.0);
        }
    }
}

#[cfg(windows)]
pub fn windows_processes() -> Vec<(u32, u32, String)> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        },
    };
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let mut processes = Vec::new();
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut available = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
    while available {
        let length = entry
            .szExeFile
            .iter()
            .position(|ch| *ch == 0)
            .unwrap_or(entry.szExeFile.len());
        processes.push((
            entry.th32ProcessID,
            entry.th32ParentProcessID,
            String::from_utf16_lossy(&entry.szExeFile[..length]),
        ));
        available = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
    }
    unsafe {
        CloseHandle(snapshot);
    }
    processes
}

#[cfg(not(windows))]
pub fn windows_processes() -> Vec<(u32, u32, String)> {
    Vec::new()
}

pub fn spawn_new_console(executable: &Path, args: &[std::ffi::OsString]) -> Result<()> {
    #[cfg(windows)]
    {
        let mut child = Command::new(executable)
            .args(args)
            .arg("--native-console")
            .arg("--terminal-native")
            .spawn()
            .context("Cannot open a new terminal window")?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (executable, args);
        anyhow::bail!(
            "No supported terminal is installed; install a terminal and rescan in Settings"
        );
    }
}

#[cfg(unix)]
pub fn unix_ids() -> (u32, u32) {
    unsafe { (libc::geteuid(), libc::getegid()) }
}

#[cfg(unix)]
pub fn unix_metadata(meta: &Metadata) -> (u32, u32, u64, u32) {
    use std::os::unix::fs::MetadataExt;
    (meta.uid(), meta.gid(), meta.nlink(), meta.mode())
}

#[cfg(unix)]
pub fn create_private_dir_0700(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let mut builder = std::fs::DirBuilder::new();
    builder.mode(0o700);
    builder.create(path)
}

#[cfg(unix)]
pub fn write_private_mode(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    use std::{
        io::Write,
        os::unix::fs::{OpenOptionsExt, PermissionsExt},
        sync::atomic::{AtomicU64, Ordering},
    };
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().context("Startup file has no parent")?;
    struct Temporary(Option<std::path::PathBuf>);
    impl Drop for Temporary {
        fn drop(&mut self) {
            if let Some(path) = &self.0 {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    let (mut temporary, mut file) = loop {
        let candidate = parent.join(format!(
            ".astra-startup-{}-{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&candidate)
        {
            Ok(file) => break (Temporary(Some(candidate)), file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error).context("Create startup temporary file"),
        }
    };
    file.set_permissions(std::fs::Permissions::from_mode(mode))?;
    file.write_all(bytes)?;
    file.flush()?;
    file.sync_all()?;
    std::fs::rename(temporary.0.as_ref().unwrap(), path).context("Save startup file")?;
    temporary.0 = None;
    let _ = crate::storage::sync_directory(parent);
    Ok(())
}

#[cfg(unix)]
pub fn process_session_ids(pid: u32) -> (i32, i32, i32) {
    let pid = pid as libc::pid_t;
    unsafe { (libc::getsid(pid), libc::getpgid(pid), libc::getsid(0)) }
}
