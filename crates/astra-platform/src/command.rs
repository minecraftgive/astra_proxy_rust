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
    const POLL_DELAYS: [Duration; 4] = [
        Duration::from_millis(1),
        Duration::from_millis(2),
        Duration::from_millis(5),
        Duration::from_millis(10),
    ];
    let deadline = Instant::now() + timeout;
    let mut attempt = 0usize;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let now = Instant::now();
                if now < deadline {
                    let delay = POLL_DELAYS[attempt.min(POLL_DELAYS.len() - 1)];
                    attempt = attempt.saturating_add(1);
                    std::thread::sleep(delay.min(deadline - now));
                    continue;
                }
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "system command exceeded its deadline",
                ));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        }
    };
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

#[cfg(test)]
#[path = "test/command_test.rs"]
mod tests;
