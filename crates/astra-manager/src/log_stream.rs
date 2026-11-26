//! Bounded, resumable log chunk reader.
use std::io;

/// First open reads at most this much of the current session.
pub const INITIAL_WINDOW: u64 = 1024 * 1024;
/// Bytes per Data event; a full chunk means more is already available.
pub const CHUNK: usize = 128 * 1024;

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
    let (device, inode) = astra_platform::platform::file_identity_sync(&file)?;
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

#[cfg(test)]
#[path = "test/log_stream_test.rs"]
mod tests;
