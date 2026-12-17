//! Bounded synchronous commands for OS setting changes, including Drop cleanup.
use std::{
    io,
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

pub const SYSTEM_COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

/// Spool output to files so a noisy or stuck child cannot fill a pipe and hang cleanup.
/// The caller supplies argv directly; no shell is used.
pub fn output(command: &mut Command) -> io::Result<Output> {
    output_with_timeout(command, SYSTEM_COMMAND_TIMEOUT)
}
fn output_with_timeout(command: &mut Command, timeout: Duration) -> io::Result<Output> {
    output_with_input(command, timeout, Stdio::null(), 1024 * 1024)
}
#[cfg(windows)]
pub fn output_holding_marker(command: &mut Command, marker: &std::fs::File) -> io::Result<Output> {
    output_with_input(
        command,
        SYSTEM_COMMAND_TIMEOUT,
        marker.try_clone()?.into(),
        1024 * 1024,
    )
}
pub(crate) fn output_with_input(
    command: &mut Command,
    timeout: Duration,
    input: Stdio,
    limit: u64,
) -> io::Result<Output> {
    use io::{Read, Seek};
    let mut stdout = tempfile::tempfile()?;
    let mut stderr = tempfile::tempfile()?;
    command
        .stdin(input)
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = command.spawn()?;
    let status = wait_with_timeout(&mut child, timeout)?;
    stdout.rewind()?;
    stderr.rewind()?;
    let mut out = Vec::new();
    let mut err = Vec::new();
    stdout.take(limit).read_to_end(&mut out)?;
    stderr.take(limit).read_to_end(&mut err)?;
    Ok(Output {
        status,
        stdout: out,
        stderr: err,
    })
}

fn kill_and_timeout(child: &mut std::process::Child) -> io::Error {
    let _ = child.kill();
    let _ = child.wait();
    io::Error::new(
        io::ErrorKind::TimedOut,
        "system command exceeded its deadline",
    )
}

fn wait_with_timeout(
    child: &mut std::process::Child,
    timeout: Duration,
) -> io::Result<std::process::ExitStatus> {
    if let Some(status) = try_wait_or_kill(child)? {
        return Ok(status);
    }
    let deadline = Instant::now() + timeout;
    #[cfg(target_os = "macos")]
    {
        if let Some(result) = wait_kqueue(child, deadline) {
            return result;
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(result) = wait_pidfd(child, deadline) {
            return result;
        }
    }
    wait_poll(child, deadline)
}

fn try_wait_or_kill(
    child: &mut std::process::Child,
) -> io::Result<Option<std::process::ExitStatus>> {
    match child.try_wait() {
        Ok(status) => Ok(status),
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(error)
        }
    }
}

fn wait_poll(
    child: &mut std::process::Child,
    deadline: Instant,
) -> io::Result<std::process::ExitStatus> {
    const POLL_DELAYS: [Duration; 4] = [
        Duration::from_millis(1),
        Duration::from_millis(2),
        Duration::from_millis(5),
        Duration::from_millis(10),
    ];
    let mut attempt = 0usize;
    loop {
        if let Some(status) = try_wait_or_kill(child)? {
            return Ok(status);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(kill_and_timeout(child));
        }
        let delay = POLL_DELAYS[attempt.min(POLL_DELAYS.len() - 1)];
        attempt = attempt.saturating_add(1);
        std::thread::sleep(delay.min(deadline - now));
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
struct OwnedRawFd(libc::c_int);

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl Drop for OwnedRawFd {
    fn drop(&mut self) {
        if self.0 >= 0 {
            unsafe {
                libc::close(self.0);
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn wait_kqueue(
    child: &mut std::process::Child,
    deadline: Instant,
) -> Option<io::Result<std::process::ExitStatus>> {
    let kq = unsafe { libc::kqueue() };
    if kq < 0 {
        return None;
    }
    let kq = OwnedRawFd(kq);
    let change = libc::kevent {
        ident: child.id() as libc::uintptr_t,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags: libc::NOTE_EXIT,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    let mut registered = false;
    loop {
        match try_wait_or_kill(child) {
            Ok(Some(status)) => return Some(Ok(status)),
            Ok(None) => {}
            Err(error) => return Some(Err(error)),
        }
        let now = Instant::now();
        if now >= deadline {
            return Some(Err(kill_and_timeout(child)));
        }
        let remaining = deadline - now;
        let ts = libc::timespec {
            tv_sec: remaining.as_secs() as libc::time_t,
            tv_nsec: remaining.subsec_nanos() as libc::c_long,
        };
        let mut event: libc::kevent = unsafe { std::mem::zeroed() };
        let (changes_ptr, nchanges) = if registered {
            (std::ptr::null(), 0)
        } else {
            (&change as *const libc::kevent, 1)
        };
        let rc = unsafe { libc::kevent(kq.0, changes_ptr, nchanges, &mut event, 1, &ts) };
        registered = true;
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if err.raw_os_error() == Some(libc::ESRCH) {
                return Some(wait_poll(child, deadline));
            }
            return None;
        }
        if rc == 0 {
            // Timed out; recheck once in case the child exited right at the deadline.
            return match try_wait_or_kill(child) {
                Ok(Some(status)) => Some(Ok(status)),
                Ok(None) => Some(Err(kill_and_timeout(child))),
                Err(error) => Some(Err(error)),
            };
        }
        if (event.flags & libc::EV_ERROR) != 0 {
            if event.data == libc::ESRCH as isize {
                return Some(wait_poll(child, deadline));
            }
            return None;
        }
        // NOTE_EXIT received: reap immediately, falling back to brief poll if zombie
        // state lags slightly behind the kqueue notification.
        return Some(wait_poll(child, deadline));
    }
}

#[cfg(target_os = "linux")]
fn wait_pidfd(
    child: &mut std::process::Child,
    deadline: Instant,
) -> Option<io::Result<std::process::ExitStatus>> {
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, child.id() as libc::pid_t, 0u32) };
    if fd < 0 {
        return None;
    }
    let fd = OwnedRawFd(fd as libc::c_int);
    loop {
        match try_wait_or_kill(child) {
            Ok(Some(status)) => return Some(Ok(status)),
            Ok(None) => {}
            Err(error) => return Some(Err(error)),
        }
        let now = Instant::now();
        if now >= deadline {
            return Some(Err(kill_and_timeout(child)));
        }
        let remaining_ms = (deadline - now)
            .as_millis()
            .clamp(1, i32::MAX as u128) as libc::c_int;
        let mut pfd = libc::pollfd {
            fd: fd.0,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, remaining_ms) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return None;
        }
        if rc == 0 {
            return match try_wait_or_kill(child) {
                Ok(Some(status)) => Some(Ok(status)),
                Ok(None) => Some(Err(kill_and_timeout(child))),
                Err(error) => Some(Err(error)),
            };
        }
        return Some(wait_poll(child, deadline));
    }
}

#[cfg(test)]
#[path = "test/command_test.rs"]
mod tests;
