//! Local executable identities for process routing. Run discovery on the target Agent.
pub mod owner;

use astra_model::ProcessInfo;
use std::path::Path;

fn push_executable(programs: &mut Vec<ProcessInfo>, pid: u32, exe: &Path) {
    if !exe.is_absolute() {
        return;
    }
    let (Some(path), Some(name)) = (exe.to_str(), exe.file_name().and_then(|s| s.to_str())) else {
        return;
    };
    programs.push(ProcessInfo {
        pid,
        path: path.to_owned(),
        name: name.to_owned(),
    });
}

/// Snapshot only executable paths. Command lines and environments may contain credentials.
pub fn running_processes() -> Vec<ProcessInfo> {
    let mut programs = Vec::new();
    collect_processes(&mut programs);
    programs.sort_unstable_by(|a, b| a.path.cmp(&b.path).then(a.pid.cmp(&b.pid)));
    programs
}

#[cfg(windows)]
fn collect_processes(programs: &mut Vec<ProcessInfo>) {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
                TH32CS_SNAPPROCESS,
            },
            Threading::{
                OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
            },
        },
    };
    struct OwnedHandle(HANDLE);
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return;
    }
    let _snapshot = OwnedHandle(snapshot);
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut buffer = vec![0u16; 4096];
    let mut available = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
    while available {
        let pid = entry.th32ProcessID;
        if pid != 0 {
            let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if !process.is_null() {
                let _process = OwnedHandle(process);
                let mut len = buffer.len() as u32;
                if unsafe { QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut len) }
                    != 0
                    && len > 0
                {
                    let exe = PathBuf::from(OsString::from_wide(&buffer[..len as usize]));
                    push_executable(programs, pid, &exe);
                }
            }
        }
        available = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
    }
}

#[cfg(target_os = "linux")]
fn collect_processes(programs: &mut Vec<ProcessInfo>) {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if let Ok(exe) = std::fs::read_link(entry.path().join("exe")) {
            let cleaned = exe
                .to_str()
                .and_then(|s| s.strip_suffix(" (deleted)"))
                .map(Path::new)
                .unwrap_or(&exe);
            push_executable(programs, pid, cleaned);
        }
    }
}

#[cfg(target_os = "macos")]
fn collect_processes(programs: &mut Vec<ProcessInfo>) {
    use std::{
        ffi::{c_int, c_void, OsStr},
        os::unix::ffi::OsStrExt,
    };
    const PROC_ALL_PIDS: u32 = 1;
    const MAX_PATH_BYTES: usize = 4096;
    extern "C" {
        fn proc_listpids(kind: u32, typeinfo: u32, buffer: *mut c_void, buffersize: c_int)
            -> c_int;
        fn proc_pidpath(pid: c_int, buffer: *mut c_void, buffersize: u32) -> c_int;
    }

    let estimated = unsafe { proc_listpids(PROC_ALL_PIDS, 0, std::ptr::null_mut(), 0) };
    if estimated <= 0 {
        return;
    }
    let capacity = (estimated as usize / std::mem::size_of::<c_int>()).saturating_add(64);
    let mut pids = vec![0 as c_int; capacity];
    let filled = unsafe {
        proc_listpids(
            PROC_ALL_PIDS,
            0,
            pids.as_mut_ptr().cast(),
            (pids.len() * std::mem::size_of::<c_int>()) as c_int,
        )
    };
    if filled <= 0 {
        return;
    }
    let count = (filled as usize / std::mem::size_of::<c_int>()).min(pids.len());
    let mut path_buf = vec![0u8; MAX_PATH_BYTES];
    for &pid in &pids[..count] {
        if pid <= 0 {
            continue;
        }
        let len = unsafe { proc_pidpath(pid, path_buf.as_mut_ptr().cast(), path_buf.len() as u32) };
        if len > 0 && (len as usize) <= path_buf.len() {
            let exe = Path::new(OsStr::from_bytes(&path_buf[..len as usize]));
            push_executable(programs, pid as u32, exe);
        }
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn collect_processes(_programs: &mut Vec<ProcessInfo>) {}

#[cfg(target_os = "linux")]
pub mod linux;

/// Bounded response for an interactive picker. The path and PID disambiguate
/// programs with the same display name. Filtering precedes the response limit.
pub fn search_processes(filter: &str) -> (Vec<ProcessInfo>, bool) {
    let query = filter.trim().to_lowercase();
    let mut programs = running_processes();
    programs.retain(|program| {
        program.path.len() <= 4096 && program.path.to_lowercase().contains(&query)
    });
    let truncated = programs.len() > 128;
    programs.truncate(128);
    (programs, truncated)
}

#[cfg(test)]
#[path = "../test/discovery_test.rs"]
mod discovery_tests;

#[cfg(windows)]
pub mod windows;
