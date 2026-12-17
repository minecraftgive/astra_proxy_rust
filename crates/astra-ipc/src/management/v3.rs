//! AMV3 persistent multiplexed management protocol with real-time push streams.
//!
//! Frame layout (16-byte big-endian header + payload):
//! - `[0..4]`  `magic`: `*b"AMV3"`
//! - `[4]`     `kind`: `FrameKind` (`u8`)
//! - `[5]`     `codec`: `Codec` (`u8`)
//! - `[6..8]`  `flags`: `u16` (big-endian)
//! - `[8..12]` `stream_id`: `u32` (big-endian)
//! - `[12..16]` `len`: `u32` (big-endian, capped at `MAX_FRAME_BYTES`)
//!
//! `v2::{Request, Response}` frames use `Codec::Json` because management payloads
//! may carry `serde_json::Value`. Control and push frames (`Subscribe`, `Unsubscribe`,
//! `PushEvent`, `Ping`, `Pong`) use `Codec::Bincode`.

use crate::management::{
    client::ManagerClient,
    v2::{Request, RequestBody, Response, MAX_FRAME_BYTES, VERSION},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fmt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{mpsc, oneshot, Mutex as AsyncMutex},
};

pub const MAGIC: [u8; 4] = *b"AMV3";
pub const HEADER_LEN: usize = 16;

const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(2400);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const LEGACY_V2_FALLBACK_TTL: Duration = Duration::from_secs(5);
const WRITER_CHANNEL_CAPACITY: usize = 256;
const SUBSCRIBER_CHANNEL_CAPACITY: usize = 64;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    RpcRequest = 1,
    RpcResponse = 2,
    Subscribe = 3,
    Unsubscribe = 4,
    PushEvent = 5,
    Ping = 6,
    Pong = 7,
}

impl TryFrom<u8> for FrameKind {
    type Error = anyhow::Error;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::RpcRequest),
            2 => Ok(Self::RpcResponse),
            3 => Ok(Self::Subscribe),
            4 => Ok(Self::Unsubscribe),
            5 => Ok(Self::PushEvent),
            6 => Ok(Self::Ping),
            7 => Ok(Self::Pong),
            other => anyhow::bail!("unknown AMV3 frame kind: {other}"),
        }
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Bincode = 1,
    Json = 2,
}

impl TryFrom<u8> for Codec {
    type Error = anyhow::Error;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Bincode),
            2 => Ok(Self::Json),
            other => anyhow::bail!("unknown AMV3 codec: {other}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub kind: FrameKind,
    pub codec: Codec,
    pub flags: u16,
    pub stream_id: u32,
    pub len: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub header: FrameHeader,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscribeRequest {
    pub cursor: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PushEvent {
    InstancesUpdated {
        cursor: u64,
        instances_json: String,
    },
    EventsResyncRequired {
        cursor: u64,
    },
}

/// Marker error returned when the peer rejects the AMV3 handshake (e.g. legacy AMV2-only server).
#[derive(Debug)]
pub struct Amv3Unsupported(pub String);

impl fmt::Display for Amv3Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "AMV3 unsupported by peer: {}", self.0)
    }
}

impl std::error::Error for Amv3Unsupported {}

pub fn encode_frame(
    kind: FrameKind,
    codec: Codec,
    flags: u16,
    stream_id: u32,
    payload: &[u8],
) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(
        payload.len() <= MAX_FRAME_BYTES,
        "AMV3 frame exceeds limit ({} > {MAX_FRAME_BYTES})",
        payload.len()
    );
    let mut buf = Vec::with_capacity(HEADER_LEN + payload.len());
    buf.extend_from_slice(&MAGIC);
    buf.push(kind as u8);
    buf.push(codec as u8);
    buf.extend_from_slice(&flags.to_be_bytes());
    buf.extend_from_slice(&stream_id.to_be_bytes());
    buf.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    buf.extend_from_slice(payload);
    Ok(buf)
}

pub fn encode_json_frame<T: Serialize>(
    kind: FrameKind,
    flags: u16,
    stream_id: u32,
    value: &T,
) -> anyhow::Result<Vec<u8>> {
    let mut buf = vec![0u8; HEADER_LEN];
    serde_json::to_writer(&mut buf, value)?;
    let len = buf.len() - HEADER_LEN;
    anyhow::ensure!(
        len <= MAX_FRAME_BYTES,
        "AMV3 frame exceeds limit ({len} > {MAX_FRAME_BYTES})"
    );
    buf[0..4].copy_from_slice(&MAGIC);
    buf[4] = kind as u8;
    buf[5] = Codec::Json as u8;
    buf[6..8].copy_from_slice(&flags.to_be_bytes());
    buf[8..12].copy_from_slice(&stream_id.to_be_bytes());
    buf[12..16].copy_from_slice(&(len as u32).to_be_bytes());
    Ok(buf)
}

pub fn encode_bincode_frame<T: Serialize>(
    kind: FrameKind,
    flags: u16,
    stream_id: u32,
    value: &T,
) -> anyhow::Result<Vec<u8>> {
    let payload = bincode::serialize(value)?;
    encode_frame(kind, Codec::Bincode, flags, stream_id, &payload)
}

pub fn decode_bincode_payload<T: serde::de::DeserializeOwned>(
    payload: &[u8],
) -> anyhow::Result<T> {
    Ok(bincode::deserialize(payload)?)
}

pub async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    kind: FrameKind,
    codec: Codec,
    flags: u16,
    stream_id: u32,
    payload: &[u8],
) -> anyhow::Result<()> {
    let bytes = encode_frame(kind, codec, flags, stream_id, payload)?;
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}

/// Read the next AMV3 frame from `reader`.
/// Returns `Ok(None)` on clean EOF before the first byte of the frame header.
pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> anyhow::Result<Option<Frame>> {
    let mut magic = [0u8; 4];
    let mut read = 0usize;
    while read < 4 {
        let n = reader.read(&mut magic[read..]).await?;
        if n == 0 {
            if read == 0 {
                return Ok(None);
            }
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "truncated AMV3 frame magic",
            )
            .into());
        }
        read += n;
    }
    anyhow::ensure!(magic == MAGIC, "invalid AMV3 frame magic");
    read_frame_after_magic(reader).await.map(Some)
}

/// Read the remaining 12 header bytes and payload after `b"AMV3"` has already been consumed.
pub async fn read_frame_after_magic<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> anyhow::Result<Frame> {
    let mut rest = [0u8; HEADER_LEN - 4];
    reader.read_exact(&mut rest).await?;
    let kind = FrameKind::try_from(rest[0])?;
    let codec = Codec::try_from(rest[1])?;
    let flags = u16::from_be_bytes([rest[2], rest[3]]);
    let stream_id = u32::from_be_bytes([rest[4], rest[5], rest[6], rest[7]]);
    let len = u32::from_be_bytes([rest[8], rest[9], rest[10], rest[11]]);
    let len_usize = len as usize;
    anyhow::ensure!(
        len_usize <= MAX_FRAME_BYTES,
        "AMV3 frame exceeds limit ({len_usize} > {MAX_FRAME_BYTES})"
    );
    let mut payload = vec![0u8; len_usize];
    if len_usize > 0 {
        reader.read_exact(&mut payload).await?;
    }
    Ok(Frame {
        header: FrameHeader {
            kind,
            codec,
            flags,
            stream_id,
            len,
        },
        payload,
    })
}

struct OutboundFrame {
    bytes: Vec<u8>,
    write_started: Option<Arc<AtomicBool>>,
}

type PendingMap = Arc<Mutex<HashMap<u32, oneshot::Sender<anyhow::Result<Frame>>>>>;
type SubscriberMap = Arc<Mutex<HashMap<u32, mpsc::Sender<PushEvent>>>>;

struct PendingGuard {
    pending: PendingMap,
    stream_id: u32,
    armed: bool,
}

impl PendingGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        if self.armed {
            let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            guard.remove(&self.stream_id);
        }
    }
}

/// Persistent multiplexed AMV3 client over a single pre-authenticated local socket.
pub struct Amv3Client {
    endpoint: PathBuf,
    writer_tx: mpsc::Sender<OutboundFrame>,
    pending: PendingMap,
    subscribers: SubscriberMap,
    next_stream_id: AtomicU32,
    alive: Arc<AtomicBool>,
}

impl fmt::Debug for Amv3Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Amv3Client")
            .field("endpoint", &self.endpoint)
            .field("alive", &self.is_alive())
            .finish()
    }
}

impl Amv3Client {
    /// Open a persistent AMV3 connection to `endpoint` and verify AMV3 support via Ping/Pong.
    pub async fn connect(endpoint: PathBuf) -> anyhow::Result<Arc<Self>> {
        let mut stream = astra_platform::platform::connect_trusted(&endpoint).await?;

        // Probe AMV3 support before sending any RPC so older AMV2-only servers can be
        // detected cleanly without ever risking double-execution of an Execute command.
        let ping_bytes = encode_frame(FrameKind::Ping, Codec::Bincode, 0, 0, &[])?;
        let handshake = tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
            stream.write_all(&ping_bytes).await?;
            stream.flush().await?;
            read_frame(&mut stream).await
        })
        .await;

        match handshake {
            Ok(Ok(Some(frame))) if frame.header.kind == FrameKind::Pong => {}
            Ok(Ok(Some(other))) => {
                return Err(Amv3Unsupported(format!(
                    "expected Pong during handshake, got {:?}",
                    other.header.kind
                ))
                .into());
            }
            Ok(Ok(None)) => {
                return Err(Amv3Unsupported("peer closed connection on AMV3 handshake".into()).into());
            }
            Ok(Err(error)) => {
                return Err(Amv3Unsupported(error.to_string()).into());
            }
            Err(_) => {
                return Err(Amv3Unsupported("AMV3 handshake timed out".into()).into());
            }
        }

        Ok(Self::from_stream(endpoint, stream))
    }

    /// Construct an `Amv3Client` from an already-connected and AMV3-ready stream.
    pub(crate) fn from_stream<S>(endpoint: PathBuf, stream: S) -> Arc<Self>
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        let (mut reader, mut writer) = tokio::io::split(stream);
        let (writer_tx, mut writer_rx) = mpsc::channel::<OutboundFrame>(WRITER_CHANNEL_CAPACITY);
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let subscribers: SubscriberMap = Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));

        let writer_pending = pending.clone();
        let writer_subscribers = subscribers.clone();
        let writer_alive = alive.clone();
        tokio::spawn(async move {
            let mut fail_reason: Option<String> = None;
            while let Some(frame) = writer_rx.recv().await {
                if let Some(flag) = &frame.write_started {
                    flag.store(true, Ordering::Release);
                }
                if let Err(err) = writer.write_all(&frame.bytes).await {
                    fail_reason = Some(format!("AMV3 write failed: {err}"));
                    break;
                }
                while let Ok(next) = writer_rx.try_recv() {
                    if let Some(flag) = &next.write_started {
                        flag.store(true, Ordering::Release);
                    }
                    if let Err(err) = writer.write_all(&next.bytes).await {
                        fail_reason = Some(format!("AMV3 write failed: {err}"));
                        break;
                    }
                }
                if fail_reason.is_some() {
                    break;
                }
                if let Err(err) = writer.flush().await {
                    fail_reason = Some(format!("AMV3 flush failed: {err}"));
                    break;
                }
            }
            let _ = writer.shutdown().await;
            fail_all(
                &writer_alive,
                &writer_pending,
                &writer_subscribers,
                fail_reason.as_deref().unwrap_or("AMV3 connection closed"),
            );
        });

        let reader_pending = pending.clone();
        let reader_subscribers = subscribers.clone();
        let reader_alive = alive.clone();
        let reader_writer_tx = writer_tx.downgrade();
        tokio::spawn(async move {
            let reason = loop {
                match read_frame(&mut reader).await {
                    Ok(Some(frame)) => match frame.header.kind {
                        FrameKind::RpcResponse | FrameKind::Pong => {
                            let tx = {
                                let mut guard =
                                    reader_pending.lock().unwrap_or_else(|e| e.into_inner());
                                guard.remove(&frame.header.stream_id)
                            };
                            if let Some(tx) = tx {
                                let _ = tx.send(Ok(frame));
                            }
                        }
                        FrameKind::PushEvent => {
                            let event: PushEvent = match frame.header.codec {
                                Codec::Bincode => match bincode::deserialize(&frame.payload) {
                                    Ok(event) => event,
                                    Err(err) => {
                                        tracing::debug!(
                                            "AMV3 failed to decode bincode PushEvent: {err}"
                                        );
                                        continue;
                                    }
                                },
                                Codec::Json => match serde_json::from_slice(&frame.payload) {
                                    Ok(event) => event,
                                    Err(err) => {
                                        tracing::debug!(
                                            "AMV3 failed to decode json PushEvent: {err}"
                                        );
                                        continue;
                                    }
                                },
                            };
                            let stream_id = frame.header.stream_id;
                            let sub_tx = {
                                let guard =
                                    reader_subscribers.lock().unwrap_or_else(|e| e.into_inner());
                                guard.get(&stream_id).cloned()
                            };
                            if let Some(sub_tx) = sub_tx {
                                if sub_tx.send(event).await.is_err() {
                                    let mut guard = reader_subscribers
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner());
                                    guard.remove(&stream_id);
                                    if let Some(wtx) = reader_writer_tx.upgrade() {
                                        if let Ok(bytes) = encode_frame(
                                            FrameKind::Unsubscribe,
                                            Codec::Bincode,
                                            0,
                                            stream_id,
                                            &[],
                                        ) {
                                            let _ = wtx.try_send(OutboundFrame {
                                                bytes,
                                                write_started: None,
                                            });
                                        }
                                    }
                                }
                            }
                        }
                        FrameKind::Ping => {
                            if let Some(wtx) = reader_writer_tx.upgrade() {
                                if let Ok(bytes) = encode_frame(
                                    FrameKind::Pong,
                                    Codec::Bincode,
                                    0,
                                    frame.header.stream_id,
                                    &frame.payload,
                                ) {
                                    let _ = wtx.try_send(OutboundFrame {
                                        bytes,
                                        write_started: None,
                                    });
                                }
                            }
                        }
                        FrameKind::RpcRequest | FrameKind::Subscribe | FrameKind::Unsubscribe => {}
                    },
                    Ok(None) => break "AMV3 peer closed connection".to_string(),
                    Err(err) => break format!("AMV3 read failed: {err}"),
                }
            };
            fail_all(&reader_alive, &reader_pending, &reader_subscribers, &reason);
        });

        Arc::new(Self {
            endpoint,
            writer_tx,
            pending,
            subscribers,
            next_stream_id: AtomicU32::new(1),
            alive,
        })
    }

    pub fn endpoint(&self) -> &Path {
        &self.endpoint
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire) && !self.writer_tx.is_closed()
    }

    fn alloc_stream_id(&self) -> u32 {
        loop {
            let id = self.next_stream_id.fetch_add(1, Ordering::Relaxed);
            if id != 0 {
                return id;
            }
        }
    }

    /// Send an AMV3 `Ping` and await the correlated `Pong`.
    pub async fn ping(&self) -> anyhow::Result<()> {
        let stream_id = self.alloc_stream_id();
        let bytes = encode_frame(FrameKind::Ping, Codec::Bincode, 0, stream_id, &[])?;
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            guard.insert(stream_id, tx);
        }
        let mut pending_guard = PendingGuard {
            pending: self.pending.clone(),
            stream_id,
            armed: true,
        };
        if self
            .writer_tx
            .send(OutboundFrame {
                bytes,
                write_started: None,
            })
            .await
            .is_err()
        {
            anyhow::bail!("AMV3 connection closed");
        }
        let frame = tokio::time::timeout(HANDSHAKE_TIMEOUT, rx)
            .await
            .map_err(|_| anyhow::anyhow!("AMV3 ping timed out"))?
            .map_err(|_| anyhow::anyhow!("AMV3 connection closed while awaiting pong"))??;
        pending_guard.disarm();
        anyhow::ensure!(
            frame.header.kind == FrameKind::Pong,
            "expected AMV3 Pong, got {:?}",
            frame.header.kind
        );
        Ok(())
    }

    /// Send one multiplexed `v2::Request` over this persistent AMV3 connection.
    pub async fn request(&self, request: Request) -> anyhow::Result<Response> {
        let written = Arc::new(AtomicBool::new(false));
        self.request_tracked(&request, &written).await
    }

    async fn request_tracked(
        &self,
        request: &Request,
        write_started: &Arc<AtomicBool>,
    ) -> anyhow::Result<Response> {
        anyhow::ensure!(self.is_alive(), "AMV3 connection closed");
        let stream_id = self.alloc_stream_id();
        let bytes = encode_json_frame(FrameKind::RpcRequest, 0, stream_id, request)?;
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            if !self.is_alive() {
                anyhow::bail!("AMV3 connection closed");
            }
            guard.insert(stream_id, tx);
        }
        let mut pending_guard = PendingGuard {
            pending: self.pending.clone(),
            stream_id,
            armed: true,
        };
        if self
            .writer_tx
            .send(OutboundFrame {
                bytes,
                write_started: Some(write_started.clone()),
            })
            .await
            .is_err()
        {
            anyhow::bail!("AMV3 connection closed");
        }
        let frame = tokio::time::timeout(DEFAULT_RPC_TIMEOUT, rx)
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "management reply timed out; outcome unknown; query operation ID before retrying"
                )
            })?
            .map_err(|_| anyhow::anyhow!("AMV3 connection closed while awaiting reply"))??;
        pending_guard.disarm();
        anyhow::ensure!(
            frame.header.kind == FrameKind::RpcResponse,
            "expected AMV3 RpcResponse, got {:?}",
            frame.header.kind
        );
        let response: Response = serde_json::from_slice(&frame.payload)?;
        anyhow::ensure!(
            response.version == VERSION,
            "management protocol v{VERSION} required"
        );
        anyhow::ensure!(
            response.id == request.id,
            "management response identity mismatch"
        );
        Ok(response)
    }

    /// Open a real-time server-pushed event subscription on this AMV3 connection.
    pub async fn subscribe(self: &Arc<Self>, cursor: u64) -> anyhow::Result<Amv3Subscription> {
        anyhow::ensure!(self.is_alive(), "AMV3 connection closed");
        let stream_id = self.alloc_stream_id();
        let bytes = encode_bincode_frame(
            FrameKind::Subscribe,
            0,
            stream_id,
            &SubscribeRequest { cursor },
        )?;
        let (tx, rx) = mpsc::channel(SUBSCRIBER_CHANNEL_CAPACITY);
        {
            let mut guard = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
            if !self.is_alive() {
                anyhow::bail!("AMV3 connection closed");
            }
            guard.insert(stream_id, tx);
        }
        if self
            .writer_tx
            .send(OutboundFrame {
                bytes,
                write_started: None,
            })
            .await
            .is_err()
        {
            let mut guard = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
            guard.remove(&stream_id);
            anyhow::bail!("AMV3 connection closed");
        }
        Ok(Amv3Subscription {
            client: Arc::clone(self),
            stream_id,
            rx,
            unsubscribed: false,
        })
    }

    fn unsubscribe_stream(&self, stream_id: u32) {
        {
            let mut guard = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
            guard.remove(&stream_id);
        }
        if let Ok(bytes) = encode_frame(FrameKind::Unsubscribe, Codec::Bincode, 0, stream_id, &[]) {
            let _ = self.writer_tx.try_send(OutboundFrame {
                bytes,
                write_started: None,
            });
        }
    }
}

fn fail_all(
    alive: &AtomicBool,
    pending: &PendingMap,
    subscribers: &SubscriberMap,
    reason: &str,
) {
    alive.store(false, Ordering::Release);
    let pending_entries: Vec<_> = {
        let mut guard = pending.lock().unwrap_or_else(|e| e.into_inner());
        guard.drain().collect()
    };
    for (_, tx) in pending_entries {
        let _ = tx.send(Err(anyhow::anyhow!("{reason}")));
    }
    let mut subs = subscribers.lock().unwrap_or_else(|e| e.into_inner());
    subs.clear();
}

/// Active push-event subscription multiplexed over an [`Amv3Client`].
pub struct Amv3Subscription {
    client: Arc<Amv3Client>,
    stream_id: u32,
    rx: mpsc::Receiver<PushEvent>,
    unsubscribed: bool,
}

impl Amv3Subscription {
    pub fn stream_id(&self) -> u32 {
        self.stream_id
    }

    pub async fn recv(&mut self) -> Option<PushEvent> {
        self.rx.recv().await
    }

    /// Convert into the underlying `mpsc::Receiver<PushEvent>`.
    /// When the receiver is later dropped, the client reader unsubscribes automatically
    /// on the next pushed event (or when the connection closes).
    pub fn into_receiver(mut self) -> mpsc::Receiver<PushEvent> {
        self.unsubscribed = true;
        // Replace with a closed dummy channel so Drop does not unsubscribe.
        let (_tx, dummy_rx) = mpsc::channel(1);
        std::mem::replace(&mut self.rx, dummy_rx)
    }
}

impl Drop for Amv3Subscription {
    fn drop(&mut self) {
        if !self.unsubscribed {
            self.client.unsubscribe_stream(self.stream_id);
        }
    }
}

#[derive(Default)]
struct PoolSlot {
    client: Option<Arc<Amv3Client>>,
    legacy_v2_until: Option<Instant>,
}

type PoolMap = Mutex<HashMap<PathBuf, Arc<AsyncMutex<PoolSlot>>>>;

fn global_pool() -> &'static PoolMap {
    static POOL: OnceLock<PoolMap> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

fn pool_slot(endpoint: &Path) -> Arc<AsyncMutex<PoolSlot>> {
    let mut guard = global_pool().lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(endpoint.to_path_buf())
        .or_insert_with(|| Arc::new(AsyncMutex::new(PoolSlot::default())))
        .clone()
}

enum PoolAcquire {
    Amv3(Arc<Amv3Client>),
    LegacyV2,
}

async fn acquire_pooled(endpoint: &Path) -> anyhow::Result<PoolAcquire> {
    let slot = pool_slot(endpoint);
    let mut guard = slot.lock().await;
    if let Some(until) = guard.legacy_v2_until {
        if Instant::now() < until {
            return Ok(PoolAcquire::LegacyV2);
        }
        guard.legacy_v2_until = None;
    }
    if let Some(client) = &guard.client {
        if client.is_alive() {
            return Ok(PoolAcquire::Amv3(Arc::clone(client)));
        }
        guard.client = None;
    }
    match Amv3Client::connect(endpoint.to_path_buf()).await {
        Ok(client) => {
            guard.client = Some(Arc::clone(&client));
            Ok(PoolAcquire::Amv3(client))
        }
        Err(err) if err.downcast_ref::<Amv3Unsupported>().is_some() => {
            guard.legacy_v2_until = Some(Instant::now() + LEGACY_V2_FALLBACK_TTL);
            Ok(PoolAcquire::LegacyV2)
        }
        Err(err) => Err(err),
    }
}

async fn evict_client(endpoint: &Path, dead: &Arc<Amv3Client>) {
    let slot = pool_slot(endpoint);
    let mut guard = slot.lock().await;
    if let Some(existing) = &guard.client {
        if Arc::ptr_eq(existing, dead) {
            guard.client = None;
        }
    }
}

/// Remove any cached pooled connection for `endpoint`.
pub async fn evict_endpoint(endpoint: impl AsRef<Path>) {
    let endpoint = endpoint.as_ref();
    let slot = pool_slot(endpoint);
    let mut guard = slot.lock().await;
    guard.client = None;
    guard.legacy_v2_until = None;
}

/// Send a management `Request` over the endpoint-keyed persistent `AMV3` connection pool.
///
/// - Lazily opens 1 persistent `AMV3` connection per endpoint path and multiplexes concurrent RPCs.
/// - For read-only `RequestBody::Query(_)`, transparently reconnects once on broken pipe.
/// - For `RequestBody::Execute(_)` and `RequestBody::Local(_)`, NEVER retries once bytes have been
///   written to the socket (only reconnects if the cached socket was already dead before writing).
/// - Automatically falls back to `ManagerClient::request_v2` if an older server rejects `AMV3`.
pub async fn request_pooled(
    endpoint: impl AsRef<Path>,
    request: Request,
) -> anyhow::Result<Response> {
    let endpoint = endpoint.as_ref();
    let is_query = matches!(request.body, RequestBody::Query(_));

    for attempt in 0..2 {
        match acquire_pooled(endpoint).await? {
            PoolAcquire::LegacyV2 => {
                return ManagerClient::new(endpoint.to_path_buf())
                    .request_v2(request)
                    .await;
            }
            PoolAcquire::Amv3(client) => {
                let write_started = Arc::new(AtomicBool::new(false));
                match client.request_tracked(&request, &write_started).await {
                    Ok(response) => return Ok(response),
                    Err(err) => {
                        if !client.is_alive() {
                            evict_client(endpoint, &client).await;
                        }
                        let written = write_started.load(Ordering::Acquire);
                        let can_retry = attempt == 0 && (is_query || !written);
                        if !can_retry {
                            return Err(err);
                        }
                    }
                }
            }
        }
    }
    unreachable!("loop always returns on attempt 1")
}

/// Subscribe to real-time server-pushed events over the pooled AMV3 connection.
pub async fn subscribe_events(
    endpoint: impl AsRef<Path>,
) -> anyhow::Result<mpsc::Receiver<PushEvent>> {
    subscribe_events_from(endpoint, 0).await
}

/// Subscribe to real-time server-pushed events starting after `cursor`.
pub async fn subscribe_events_from(
    endpoint: impl AsRef<Path>,
    cursor: u64,
) -> anyhow::Result<mpsc::Receiver<PushEvent>> {
    let endpoint = endpoint.as_ref();
    for attempt in 0..2 {
        match acquire_pooled(endpoint).await? {
            PoolAcquire::LegacyV2 => {
                return Err(Amv3Unsupported(
                    "push-stream subscriptions require an AMV3-capable manager".into(),
                )
                .into());
            }
            PoolAcquire::Amv3(client) => match client.subscribe(cursor).await {
                Ok(sub) => return Ok(sub.into_receiver()),
                Err(err) => {
                    if !client.is_alive() {
                        evict_client(endpoint, &client).await;
                    }
                    if attempt == 1 {
                        return Err(err);
                    }
                }
            },
        }
    }
    unreachable!("loop always returns on attempt 1")
}

#[cfg(test)]
#[path = "test/v3_test.rs"]
mod tests;
