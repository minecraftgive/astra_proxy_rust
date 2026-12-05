//! Management IPC carries metadata only.
use astra_platform::platform::LocalStream as UnixStream;
use serde::{de::DeserializeOwned, Serialize};
use std::io;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub mod control;
pub mod instance;
pub mod management;
pub mod progress;
pub mod session;

pub const API_VERSION: u16 = 6;
const MAX_MESSAGE_BYTES: u32 = 8192;
const MANAGEMENT_MAX_MESSAGE_BYTES: u32 = 8 * 1024 * 1024;

pub async fn send<T: Serialize>(stream: &mut UnixStream, message: &T) -> io::Result<()> {
    send_bounded(stream, message, MAX_MESSAGE_BYTES).await
}

/// Management messages may include configuration text, unlike route frames.
pub async fn send_management<T: Serialize>(
    stream: &mut (impl tokio::io::AsyncWrite + Unpin),
    message: &T,
) -> io::Result<()> {
    send_bounded(stream, message, MANAGEMENT_MAX_MESSAGE_BYTES).await
}

async fn send_bounded<T: Serialize>(
    stream: &mut (impl tokio::io::AsyncWrite + Unpin),
    message: &T,
    limit: u32,
) -> io::Result<()> {
    let data =
        bincode::serialize(message).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if data.len() > limit as usize {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "oversized IPC frame",
        ));
    }
    stream.write_u32(data.len() as u32).await?;
    stream.write_all(&data).await
}

pub async fn receive<T: DeserializeOwned>(stream: &mut UnixStream) -> io::Result<T> {
    receive_bounded(stream, MAX_MESSAGE_BYTES).await
}

pub async fn receive_management<T: DeserializeOwned>(
    stream: &mut (impl tokio::io::AsyncRead + Unpin),
) -> io::Result<T> {
    receive_bounded(stream, MANAGEMENT_MAX_MESSAGE_BYTES).await
}

/// Read a management DTO whose first field is a u16 protocol version. Inspect
/// that stable prefix before decoding fields added by a newer wire contract.
pub async fn receive_management_versioned<T: DeserializeOwned>(
    stream: &mut (impl tokio::io::AsyncRead + Unpin),
    expected: u16,
) -> io::Result<T> {
    let frame = receive_frame(stream, MANAGEMENT_MAX_MESSAGE_BYTES).await?;
    let prefix: [u8; 2] = frame
        .get(..2)
        .and_then(|v| v.try_into().ok())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "missing management protocol version",
            )
        })?;
    let version = u16::from_le_bytes(prefix);
    if version != expected {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!(
            "incompatible management protocol: peer version {version}, expected {expected}; update the matching core and manager"
        )));
    }
    bincode::deserialize(&frame).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

async fn receive_bounded<T: DeserializeOwned>(
    stream: &mut (impl tokio::io::AsyncRead + Unpin),
    limit: u32,
) -> io::Result<T> {
    let frame = receive_frame(stream, limit).await?;
    bincode::deserialize(&frame).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

async fn receive_frame(
    stream: &mut (impl tokio::io::AsyncRead + Unpin),
    limit: u32,
) -> io::Result<Vec<u8>> {
    let len = stream.read_u32().await?;
    if len == 0 || len > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid IPC frame length",
        ));
    }
    let mut frame = vec![0u8; len as usize];
    stream.read_exact(&mut frame).await?;
    Ok(frame)
}

#[cfg(test)]
#[path = "test/version_test.rs"]
mod version_tests;

#[cfg(test)]
#[path = "test/framing_test.rs"]
mod framing_tests;

pub use astra_platform::platform::shutdown_signal;
