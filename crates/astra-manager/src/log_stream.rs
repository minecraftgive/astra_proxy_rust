//! Bounded, resumable log transport.
#[cfg(test)]
use astra_platform::platform::LocalStream as UnixStream;
use std::io;
#[cfg(test)]
use std::{path::PathBuf, time::Duration};
#[cfg(test)]
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt},
    time::{interval, timeout},
};

#[cfg(test)]
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(crate) struct LogCursor {
    pub device: u64,
    pub inode: u64,
    pub offset: u64,
}

#[cfg(test)]
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) enum LogEvent {
    Data {
        bytes: Vec<u8>,
        cursor: LogCursor,
        reset: bool,
        skip_prefix: bool,
    },
    Waiting,
    Error(String),
}

#[cfg(test)]
async fn send(stream: &mut UnixStream, event: &LogEvent) -> io::Result<()> {
    timeout(
        Duration::from_secs(3),
        astra_ipc::send_management(stream, event),
    )
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Log subscriber is too slow"))?
}
#[cfg(test)]
async fn wait(stream: &mut UnixStream, timer: &mut tokio::time::Interval) -> io::Result<bool> {
    tokio::select! { _ = timer.tick() => Ok(true), _ = stream.read_u8() => Ok(false) }
}
/// First open reads at most this much of the current session.
pub const INITIAL_WINDOW: u64 = 1024 * 1024;
/// Bytes per Data event; a full chunk means more is already available.
pub const CHUNK: usize = 128 * 1024;

#[cfg(unix)]
fn sync_file_identity(file: &std::fs::File) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
fn sync_file_identity(file: &std::fs::File) -> io::Result<(u64, u64)> {
    let cloned = file.try_clone()?;
    let compute = move || -> io::Result<(u64, u64)> {
        let rt = tokio::runtime::Builder::new_current_thread().build()?;
        rt.block_on(async move {
            let tokio_file = tokio::fs::File::from_std(cloned);
            astra_platform::platform::file_identity(&tokio_file).await
        })
    };
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::spawn(compute)
            .join()
            .map_err(|_| io::Error::other("file identity thread panicked"))?
    } else {
        compute()
    }
}

/// Read one bounded chunk directly into typed management v2 types without an IPC stream pair.
pub fn read_chunk<'a>(
    path: &std::path::Path,
    cursor: impl Into<Option<&'a astra_ipc::management::v2::LogCursor>>,
) -> anyhow::Result<astra_ipc::management::v2::LogChunk> {
    use astra_ipc::management::v2::{ErrorCode, LogChunk, LogCursor};
    use std::io::{Read, Seek, SeekFrom};

    let cursor = cursor.into();
    let parsed_cursor = cursor
        .map(|c| {
            let device = c.device.parse::<u64>().map_err(|error| {
                crate::error::classified(ErrorCode::InvalidRequest, error.into())
            })?;
            let inode = c.inode.parse::<u64>().map_err(|error| {
                crate::error::classified(ErrorCode::InvalidRequest, error.into())
            })?;
            let offset = c.offset.parse::<u64>().map_err(|error| {
                crate::error::classified(ErrorCode::InvalidRequest, error.into())
            })?;
            Ok::<_, anyhow::Error>((device, inode, offset))
        })
        .transpose()?;

    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(LogChunk::Waiting);
        }
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Log path is not a regular file",
        )
        .into());
    }
    let (device, inode) = sync_file_identity(&file)?;
    let len = metadata.len();
    let same_file = parsed_cursor.is_some_and(|(d, i, _)| d == device && i == inode);
    let reset = !same_file || parsed_cursor.is_some_and(|(_, _, o)| o > len);
    let offset = match parsed_cursor {
        Some((_, _, o)) if same_file && o <= len => o,
        Some(_) => 0,
        None => len.saturating_sub(INITIAL_WINDOW),
    };
    let mut skip_prefix = false;
    if parsed_cursor.is_none() && offset > 0 {
        file.seek(SeekFrom::Start(offset - 1))?;
        let mut prev = [0u8; 1];
        file.read_exact(&mut prev)?;
        skip_prefix = prev[0] != b'\n';
    }
    file.seek(SeekFrom::Start(offset))?;
    // Fill whole chunks so a full one reliably signals a backlog.
    let mut bytes = Vec::with_capacity(CHUNK);
    let n = (&mut file).take(CHUNK as u64).read_to_end(&mut bytes)?;
    let next_offset = offset + n as u64;
    let next = LogCursor {
        device: device.to_string(),
        inode: inode.to_string(),
        offset: next_offset.to_string(),
    };
    let more = next_offset < len;
    Ok(LogChunk::Data {
        bytes,
        cursor: next,
        reset,
        skip_prefix,
        more,
    })
}

/// What a subscriber follows: one file, or a source's current session, which
/// is re-resolved on every poll so a restarted process's new session replaces
/// the old one (the cursor's file identity then reports `reset`).
#[cfg(test)]
#[derive(Clone, Debug)]
pub enum LogPath {
    Fixed(PathBuf),
    Current { home: PathBuf, source: String },
}
#[cfg(test)]
impl From<PathBuf> for LogPath {
    fn from(path: PathBuf) -> Self {
        Self::Fixed(path)
    }
}
#[cfg(test)]
impl LogPath {
    pub fn current(home: &std::path::Path, source: impl Into<String>) -> Self {
        Self::Current {
            home: home.to_owned(),
            source: source.into(),
        }
    }
    fn resolve(&self) -> Option<PathBuf> {
        match self {
            Self::Fixed(path) => Some(path.clone()),
            Self::Current { home, source } => astra_platform::log_sessions::current(home, source),
        }
    }
}

#[cfg(test)]
pub async fn serve(mut stream: UnixStream, path: impl Into<LogPath>, cursor: Option<LogCursor>) {
    if let Err(error) = tail(&mut stream, path.into(), cursor).await {
        let _ = send(
            &mut stream,
            &LogEvent::Error(format!("Read log stream: {error}")),
        )
        .await;
    }
}
#[cfg(test)]
async fn tail(
    stream: &mut UnixStream,
    path: LogPath,
    mut cursor: Option<LogCursor>,
) -> io::Result<()> {
    let mut timer = interval(crate::UI_REFRESH_INTERVAL);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut waiting = false;
    loop {
        let opened = match path.resolve() {
            Some(path) => tokio::fs::File::open(&path).await,
            None => Err(io::ErrorKind::NotFound.into()),
        };
        let mut file = match opened {
            Ok(file) => {
                waiting = false;
                file
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if !waiting {
                    send(stream, &LogEvent::Waiting).await?;
                    waiting = true;
                }
                if !wait(stream, &mut timer).await? {
                    return Ok(());
                }
                continue;
            }
            Err(error) => return Err(error),
        };
        let metadata = file.metadata().await?;
        if !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Log path is not a regular file",
            ));
        }
        let (device, inode) = astra_platform::platform::file_identity(&file).await?;
        let same_file = cursor.is_some_and(|c| c.device == device && c.inode == inode);
        let reset = !same_file || cursor.is_some_and(|c| c.offset > metadata.len());
        let offset = match cursor {
            Some(c) if same_file && c.offset <= metadata.len() => c.offset,
            Some(_) => 0,
            None => metadata.len().saturating_sub(INITIAL_WINDOW),
        };
        let mut skip_prefix = false;
        if cursor.is_none() && offset > 0 {
            file.seek(std::io::SeekFrom::Start(offset - 1)).await?;
            skip_prefix = file.read_u8().await? != b'\n';
        }
        file.seek(std::io::SeekFrom::Start(offset)).await?;
        // Fill whole chunks so a full one reliably signals a backlog.
        let mut bytes = Vec::with_capacity(CHUNK);
        let n = (&mut file)
            .take(CHUNK as u64)
            .read_to_end(&mut bytes)
            .await?;
        let next = LogCursor {
            device,
            inode,
            offset: offset + n as u64,
        };
        if n > 0 || reset {
            send(
                stream,
                &LogEvent::Data {
                    bytes,
                    cursor: next,
                    reset,
                    skip_prefix,
                },
            )
            .await?;
        }
        cursor = Some(next);
        if n == 0 && !wait(stream, &mut timer).await? {
            return Ok(());
        }
    }
}

#[cfg(test)]
#[path = "test/log_stream_test.rs"]
mod tests;
