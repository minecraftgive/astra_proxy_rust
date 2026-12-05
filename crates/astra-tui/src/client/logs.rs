use crate::client::protocol::{self, Action, LogLevel};
use crate::client::{i18n::t, tr};
use anyhow::Result;
use astra_ipc::management::v2;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    collections::VecDeque,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};
use tokio::{sync::mpsc, task::JoinHandle};

const INITIAL_WINDOW: u64 = 1024 * 1024;
const CHUNK: usize = 128 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogSession {
    pub id: String,
    pub started_ms: u64,
    pub size: u64,
    pub current: bool,
}

impl From<v2::LogSessionInfo> for LogSession {
    fn from(value: v2::LogSessionInfo) -> Self {
        Self {
            id: value.id,
            started_ms: value.started_ms,
            size: value.size,
            current: value.current,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogCursor {
    pub device: u64,
    pub inode: u64,
    pub offset: u64,
}

impl From<v2::LogCursor> for LogCursor {
    fn from(value: v2::LogCursor) -> Self {
        Self {
            device: value.device,
            inode: value.inode,
            offset: value.offset,
        }
    }
}

impl From<LogCursor> for v2::LogCursor {
    fn from(value: LogCursor) -> Self {
        Self {
            device: value.device,
            inode: value.inode,
            offset: value.offset,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogChunk {
    Waiting,
    Data {
        bytes: Vec<u8>,
        cursor: LogCursor,
        reset: bool,
        skip_prefix: bool,
        more: bool,
        sessions: Option<Vec<LogSession>>,
    },
    Error(String),
}

pub fn list_sessions(home: &Path, source: &str) -> Vec<LogSession> {
    let current = astra_platform::log_sessions::current(home, source);
    astra_platform::log_sessions::list(home, source)
        .into_iter()
        .map(|session| LogSession {
            id: session.id,
            started_ms: session.started_ms,
            size: session.size,
            current: current.as_ref() == Some(&session.path),
        })
        .collect()
}

fn read_source_chunk(
    home: &Path,
    source: &str,
    session: Option<&str>,
    cursor: Option<&LogCursor>,
) -> Result<LogChunk> {
    let path = match session {
        Some(id) => astra_platform::log_sessions::resolve(home, source, id)
            .ok_or_else(|| anyhow::anyhow!("Log session unavailable"))?,
        None => match astra_platform::log_sessions::current(home, source) {
            Some(path) => path,
            None => return Ok(LogChunk::Waiting),
        },
    };
    let mut file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LogChunk::Waiting);
        }
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    anyhow::ensure!(metadata.is_file(), "Log path is not a regular file");
    let (device, inode) = astra_platform::platform::file_identity_sync(&file)?;
    let len = metadata.len();
    let same_file = cursor.is_some_and(|c| c.device == device && c.inode == inode);
    let reset = !same_file || cursor.is_some_and(|c| c.offset > len);
    let offset = match cursor {
        Some(c) if same_file && c.offset <= len => c.offset,
        Some(_) => 0,
        None => len.saturating_sub(INITIAL_WINDOW),
    };
    let mut skip_prefix = false;
    if cursor.is_none() && offset > 0 {
        file.seek(SeekFrom::Start(offset - 1))?;
        let mut prev = [0u8; 1];
        file.read_exact(&mut prev)?;
        skip_prefix = prev[0] != b'\n';
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::with_capacity(CHUNK);
    let n = (&mut file).take(CHUNK as u64).read_to_end(&mut bytes)?;
    let next_offset = offset + n as u64;
    let next = LogCursor {
        device,
        inode,
        offset: next_offset,
    };
    let more = next_offset < len;
    Ok(LogChunk::Data {
        bytes,
        cursor: next,
        reset,
        skip_prefix,
        more,
        sessions: None,
    })
}

/// Common log controls, shared by native and terminal help.
pub const KEY_HELP: &str = "m memory limit · / search · f filter · v level · Space pause\nn/N next/previous · w wrap · L capture · r reconnect · End follow · Esc back";

#[derive(Clone, Serialize, Deserialize, Default)]
pub enum Mode {
    #[default]
    Browse,
    Filter(String),
    Search(String),
    DisplayLevel(usize),
    CaptureLevel(usize),
    MemoryLimit(String),
    /// Picking a log session; the index is into `Viewer::sessions`.
    Session(usize),
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub level_order_version: u8,
    pub filter: String,
    pub search: String,
    pub min_level: Option<LogLevel>,
    pub follow: bool,
    pub mode: Mode,
    #[serde(default = "default_memory_lines")]
    pub memory_lines: usize,
    #[serde(default)]
    pub wrap: bool,
    /// A selected earlier session; never persisted, so every launch starts on
    /// the current session.
    #[serde(skip)]
    pub session: Option<String>,
}
pub fn default_memory_lines() -> usize {
    5000
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            level_order_version: 1,
            filter: String::new(),
            search: String::new(),
            min_level: None,
            follow: true,
            mode: Mode::Browse,
            memory_lines: default_memory_lines(),
            wrap: false,
            session: None,
        }
    }
}
pub struct Feed {
    pub task: JoinHandle<()>,
    pub receiver: mpsc::Receiver<LogChunk>,
}
impl Drop for Feed {
    fn drop(&mut self) {
        self.task.abort();
    }
}
#[derive(Clone)]
pub struct Record {
    pub text: std::sync::Arc<str>,
    pub level: Option<LogLevel>,
}
/// A view-owned snapshot: redraws share immutable text and only rebuild on change.
#[derive(Default)]
pub struct PresentationCache {
    signature: Option<(u64, u64, String, Option<LogLevel>, bool)>,
    pub rows: std::sync::Arc<[Record]>,
    pub width_chars: usize,
}
impl PresentationCache {
    pub fn update(&mut self, viewer: &Viewer) {
        let signature = (
            viewer.generation,
            if viewer.paused() {
                viewer.frozen_revision
            } else {
                viewer.content_revision
            },
            viewer.settings.filter.clone(),
            viewer.settings.min_level,
            viewer.paused(),
        );
        if self.signature.as_ref() == Some(&signature) {
            return;
        }
        let rows: Vec<_> = viewer.visible().into_iter().cloned().collect();
        self.width_chars = rows
            .iter()
            .map(|r| r.text.chars().count())
            .max()
            .unwrap_or(0);
        self.rows = rows.into();
        self.signature = Some(signature);
    }
}
pub enum Command {
    None,
    Close,
    Reconnect,
    Capture(LogLevel),
    /// Reconnect to another session; `None` is the current session.
    Session(Option<String>),
}
pub struct Viewer {
    pub notify: std::sync::Arc<tokio::sync::Notify>,
    pub name: String,
    pub settings: Settings,
    pub capture_level: LogLevel,
    pub capture_supported: bool,
    pub cursor: Option<LogCursor>,
    pub feed: Option<Feed>,
    pub records: VecDeque<Record>,
    pub partial: Vec<u8>,
    pub skip_line: bool,
    pub bytes: usize,
    pub dropped: usize,
    pub top: usize,
    pub horizontal: u16,
    pub status: String,
    pub viewport_height: Cell<usize>,
    pub viewport_width: Cell<u16>,
    pub source: std::path::PathBuf,
    /// Sessions of this source, newest first, as listed when connecting.
    pub sessions: Vec<LogSession>,
    /// Local directory holding this source's session files (display only).
    pub source_dir: std::path::PathBuf,
    pub manager_socket: Option<PathBuf>,
    pub frozen: Option<(VecDeque<Record>, String)>,
    pub revision: u64,
    vim_g: bool,
    generation: u64,
    content_revision: u64,
    frozen_revision: u64,
}
impl Viewer {
    pub fn with_notify(mut self, notify: std::sync::Arc<tokio::sync::Notify>) -> Self {
        self.notify = notify;
        self
    }
    pub fn with_manager_socket(mut self, socket: PathBuf) -> Self {
        self.manager_socket = Some(socket);
        self
    }
    pub fn new(name: String, mut settings: Settings) -> Self {
        static NEXT_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        settings.memory_lines = settings.memory_lines.clamp(1, 100_000);
        if settings.level_order_version == 0 {
            match &mut settings.mode {
                Mode::DisplayLevel(index) if *index >= 3 => *index += 1,
                Mode::CaptureLevel(index) if *index >= 2 => *index += 1,
                _ => {}
            }
            settings.level_order_version = 1;
        }
        Self {
            notify: Default::default(),
            name,
            settings,
            capture_level: LogLevel::Info,
            capture_supported: true,
            cursor: None,
            feed: None,
            records: VecDeque::new(),
            partial: vec![],
            skip_line: false,
            bytes: 0,
            dropped: 0,
            top: 0,
            horizontal: 0,
            status: t("连接中").into(),
            viewport_height: Cell::new(10),
            viewport_width: Cell::new(80),
            source: Default::default(),
            sessions: vec![],
            source_dir: Default::default(),
            manager_socket: None,
            frozen: None,
            revision: 0,
            vim_g: false,
            generation: NEXT_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            content_revision: 0,
            frozen_revision: 0,
        }
    }
    pub async fn connect(&mut self, home_or_socket: &Path) -> Result<()> {
        let is_tui = crate::client::tui_log::source_name(&self.name).is_some();
        let rpc_socket = if is_tui {
            None
        } else if let Some(socket) = &self.manager_socket {
            Some(socket.clone())
        } else if let Some(remote) = protocol::target() {
            Some(remote)
        } else if !home_or_socket.is_dir() && !home_or_socket.as_os_str().is_empty() {
            Some(home_or_socket.to_path_buf())
        } else {
            None
        };
        let (home, source) = if !self.source_dir.as_os_str().is_empty() {
            let source = self
                .source_dir
                .file_name()
                .and_then(|s| s.to_str())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    crate::client::tui_log::source_name(&self.name)
                        .unwrap_or(&self.name)
                        .to_owned()
                });
            let home = self
                .source_dir
                .parent()
                .and_then(|logs| logs.parent())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| {
                    if home_or_socket.join("logs").is_dir() || home_or_socket.is_dir() {
                        home_or_socket.to_path_buf()
                    } else {
                        home_or_socket
                            .parent()
                            .unwrap_or(Path::new("."))
                            .to_path_buf()
                    }
                });
            (home, source)
        } else {
            let source = crate::client::tui_log::source_name(&self.name)
                .unwrap_or(&self.name)
                .to_owned();
            let home = if home_or_socket.join("logs").is_dir() || home_or_socket.is_dir() {
                home_or_socket.to_path_buf()
            } else {
                home_or_socket
                    .parent()
                    .unwrap_or(Path::new("."))
                    .to_path_buf()
            };
            self.source_dir = astra_platform::log_sessions::session_dir(&home, &source);
            (home, source)
        };
        if self.sessions.is_empty() && rpc_socket.is_none() {
            self.sessions = list_sessions(&home, &source);
        }
        self.update_source();
        let (sender, receiver) = mpsc::channel(16);
        let notify = self.notify.clone();
        let session = self.settings.session.clone();
        let mut cursor = self.cursor;
        let task = tokio::spawn(async move {
            let mut sent_waiting = false;
            loop {
                let chunk = if let Some(socket) = &rpc_socket {
                    match protocol::log_chunk(
                        socket,
                        source.clone(),
                        session.clone(),
                        cursor.map(Into::into),
                        Some(CHUNK),
                        None,
                    )
                    .await
                    {
                        Ok(reply) if reply.waiting => LogChunk::Waiting,
                        Ok(reply) => {
                            let sessions = if reply.sessions.is_empty() {
                                None
                            } else {
                                Some(reply.sessions.into_iter().map(Into::into).collect())
                            };
                            match reply.cursor {
                                Some(next) => LogChunk::Data {
                                    bytes: reply.text.into_bytes(),
                                    cursor: next.into(),
                                    reset: reply.reset,
                                    skip_prefix: reply.skip_prefix,
                                    more: reply.more,
                                    sessions,
                                },
                                None => LogChunk::Waiting,
                            }
                        }
                        Err(error) => {
                            LogChunk::Error(tr!("Log disconnected: {}", format!("{error:#}")))
                        }
                    }
                } else {
                    let home_arg = home.clone();
                    let source_arg = source.clone();
                    let session_arg = session.clone();
                    let cursor_arg = cursor;
                    match tokio::task::spawn_blocking(move || {
                        read_source_chunk(
                            &home_arg,
                            &source_arg,
                            session_arg.as_deref(),
                            cursor_arg.as_ref(),
                        )
                    })
                    .await
                    {
                        Ok(Ok(chunk)) => chunk,
                        Ok(Err(error)) => {
                            LogChunk::Error(tr!("Log disconnected: {}", format!("{error:#}")))
                        }
                        Err(error) => {
                            LogChunk::Error(tr!("Log disconnected: {}", error.to_string()))
                        }
                    }
                };
                match &chunk {
                    LogChunk::Waiting => {
                        if sent_waiting {
                            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                            continue;
                        }
                        sent_waiting = true;
                        let sent = sender.send(chunk).await;
                        notify.notify_one();
                        if sent.is_err() {
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                    }
                    LogChunk::Data {
                        bytes,
                        cursor: next,
                        reset,
                        more,
                        sessions,
                        ..
                    } => {
                        sent_waiting = false;
                        let unchanged =
                            cursor.is_some() && bytes.is_empty() && !*reset && sessions.is_none();
                        let backlog = *more;
                        cursor = Some(*next);
                        if !unchanged {
                            let sent = sender.send(chunk).await;
                            notify.notify_one();
                            if sent.is_err() {
                                break;
                            }
                        }
                        if !backlog {
                            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                        }
                    }
                    LogChunk::Error(_) => {
                        let _ = sender.send(chunk).await;
                        notify.notify_one();
                        break;
                    }
                }
            }
        });
        self.feed = Some(Feed { task, receiver });
        self.status = t("实时连接").into();
        Ok(())
    }
    /// Index in `sessions` of the session being shown.
    pub fn selected_session_index(&self) -> usize {
        self.sessions
            .iter()
            .position(|session| match &self.settings.session {
                Some(id) => &session.id == id,
                None => session.current,
            })
            .unwrap_or(0)
    }
    /// The command that shows `sessions[index]`; the current one follows live.
    pub fn select_session(&mut self, index: usize) -> Command {
        let Some(session) = self.sessions.get(index) else {
            return Command::None;
        };
        Command::Session((!session.current).then(|| session.id.clone()))
    }
    fn update_source(&mut self) {
        let index = self.selected_session_index();
        self.source = match self.sessions.get(index) {
            Some(session) => self.source_dir.join(format!("{}.log", session.id)),
            None => self.source_dir.clone(),
        };
    }
    /// Install the session list fetched for this source.
    pub fn set_sessions(
        &mut self,
        sessions: Vec<LogSession>,
        source_dir: std::path::PathBuf,
    ) {
        self.sessions = sessions;
        self.source_dir = source_dir;
        // A selected session that no longer exists falls back to the current one.
        if let Some(id) = &self.settings.session {
            if !self.sessions.iter().any(|session| &session.id == id) {
                self.settings.session = None;
            }
        }
        self.update_source();
    }
    /// One picker row per session: start time, size, and which is current.
    pub fn session_choices(&self) -> Vec<String> {
        self.sessions
            .iter()
            .map(|session| {
                let size = crate::client::format::format_bytes(session.size);
                let start = session_time(session.started_ms);
                if session.current {
                    tr!("本次会话 · {} · {}", start, size)
                } else {
                    format!("{start} · {size}")
                }
            })
            .collect()
    }
    /// Which session is shown, for status lines.
    pub fn session_label(&self) -> String {
        match (
            &self.settings.session,
            self.sessions.get(self.selected_session_index()),
        ) {
            (None, Some(session)) => {
                tr!("会话：本次（{}）", session_time(session.started_ms))
            }
            (None, None) => t("会话：本次").into(),
            (Some(_), Some(session)) => {
                tr!("会话：历史（{}）", session_time(session.started_ms))
            }
            (Some(id), None) => tr!("会话：历史（{}）", id),
        }
    }
    pub fn stop(&mut self) {
        self.feed = None;
        self.status = t("已停止订阅；r 重连").into();
        self.revision = self.revision.wrapping_add(1);
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn set_capture_supported(&mut self, supported: bool) {
        self.capture_supported = supported;
        if !supported && matches!(self.settings.mode, Mode::CaptureLevel(_)) {
            self.cancel_input();
        }
    }
    pub fn paused(&self) -> bool {
        self.frozen.is_some()
    }
    pub fn toggle_pause(&mut self) {
        if self.frozen.take().is_some() {
            self.settings.follow = true;
            self.top = self
                .display_len()
                .saturating_sub(self.viewport_height.get());
        } else {
            self.top = if self.settings.follow {
                self.display_len()
                    .saturating_sub(self.viewport_height.get())
            } else {
                self.top
            };
            self.frozen = Some((
                self.records.clone(),
                crate::client::tui_log::stamp(astra_ipc::progress::now_ms()),
            ));
            self.frozen_revision = self.content_revision;
            self.settings.follow = false;
        }
        self.revision = self.revision.wrapping_add(1);
    }
    pub fn cancel_input(&mut self) {
        self.settings.mode = Mode::Browse;
        self.vim_g = false;
    }
    pub fn capture_changed(&mut self, level: LogLevel) {
        self.capture_level = level;
        self.settings.mode = Mode::Browse;
    }
    pub fn paste(&mut self, text: &str) {
        match &mut self.settings.mode {
            Mode::Filter(input) | Mode::Search(input) | Mode::MemoryLimit(input) => {
                input.extend(text.chars().filter(|c| !c.is_control()))
            }
            _ => {}
        }
    }
    pub fn poll(&mut self) -> Option<String> {
        let mut events = vec![];
        let mut disconnected = false;
        if let Some(feed) = &mut self.feed {
            for _ in 0..32 {
                match feed.receiver.try_recv() {
                    Ok(event) => events.push(event),
                    Err(mpsc::error::TryRecvError::Empty) => break,
                    Err(_) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        for event in events {
            if let LogChunk::Error(error) = event {
                self.stop();
                self.status = error.clone();
                return Some(error);
            }
            self.apply(event);
        }
        if disconnected && self.feed.is_some() {
            self.stop();
            return Some(t("Log subscription disconnected; continue to reconnect").into());
        }
        None
    }
    pub fn apply(&mut self, event: LogChunk) {
        self.revision = self.revision.wrapping_add(1);
        match event {
            LogChunk::Waiting => self.status = t("等待实例产生日志（订阅保持连接）").into(),
            LogChunk::Data {
                bytes,
                cursor,
                reset,
                skip_prefix,
                sessions,
                ..
            } => {
                if let Some(sessions) = sessions {
                    self.sessions = sessions;
                    self.update_source();
                }
                if reset {
                    if self.cursor.is_some() {
                        self.push(
                            t(if self.settings.session.is_none() {
                                "── 新的日志会话开始 ──"
                            } else {
                                "── 日志已轮换或截断，继续接收 ──"
                            })
                            .into(),
                        );
                    }
                    self.partial.clear();
                    self.skip_line = skip_prefix;
                }
                self.cursor = Some(cursor);
                self.status = t("实时连接").into();
                self.partial.extend(bytes);
                while let Some(end) = self.partial.iter().position(|b| *b == b'\n') {
                    let mut line: Vec<_> = self.partial.drain(..=end).collect();
                    line.pop();
                    if self.skip_line {
                        self.skip_line = false;
                    } else {
                        if line.len() > 64 * 1024 {
                            line.truncate(64 * 1024);
                            line.extend_from_slice(t(" [超长行已截断]").as_bytes());
                        }
                        self.push(strip_ansi(&String::from_utf8_lossy(&line)));
                    }
                }
                if self.skip_line {
                    self.partial.clear();
                } else if self.partial.len() > 64 * 1024 {
                    let prefix = self.partial.drain(..64 * 1024).collect::<Vec<_>>();
                    self.push(tr!(
                        "{} [超长行已截断]",
                        strip_ansi(&String::from_utf8_lossy(&prefix))
                    ));
                    self.partial.clear();
                    self.skip_line = true;
                }
            }
            LogChunk::Error(_) => {}
        }
    }
    pub fn push(&mut self, text: String) {
        self.bytes += text.len();
        let level = detect_level(&text);
        self.revision = self.revision.wrapping_add(1);
        self.content_revision = self.content_revision.wrapping_add(1);
        self.records.push_back(Record {
            text: text.into(),
            level,
        });
        self.evict();
    }
    pub fn evict(&mut self) {
        // The manager streams an existing on-disk log: eviction never loses its source.
        let before = self.records.len();
        while self.records.len() > self.settings.memory_lines || self.bytes > 2 * 1024 * 1024 {
            if let Some(line) = self.records.pop_front() {
                self.bytes -= line.text.len();
                self.dropped += 1;
                if self.frozen.is_none() && self.matches(&line) {
                    self.top = self.top.saturating_sub(self.row_count(&line));
                }
            }
        }
        if self.records.len() != before {
            self.content_revision = self.content_revision.wrapping_add(1);
            self.revision = self.revision.wrapping_add(1);
        }
    }
    pub fn matches(&self, line: &Record) -> bool {
        self.settings.min_level.is_none_or(|min| {
            line.level
                .is_none_or(|level| level.severity() >= min.severity())
        }) && (self.settings.filter.is_empty()
            || line
                .text
                .to_lowercase()
                .contains(&self.settings.filter.to_lowercase()))
    }
    pub fn visible(&self) -> Vec<&Record> {
        let filter = self.settings.filter.to_lowercase();
        self.frozen
            .as_ref()
            .map_or(&self.records, |(records, _)| records)
            .iter()
            .filter(|line| {
                self.settings.min_level.is_none_or(|min| {
                    line.level
                        .is_none_or(|level| level.severity() >= min.severity())
                }) && (filter.is_empty() || line.text.to_lowercase().contains(&filter))
            })
            .collect()
    }
    pub fn browsing(&self) -> bool {
        matches!(self.settings.mode, Mode::Browse)
    }
    pub fn accepts_text_input(&self) -> bool {
        matches!(
            self.settings.mode,
            Mode::Filter(_) | Mode::Search(_) | Mode::MemoryLimit(_)
        )
    }
    pub fn row_count(&self, record: &Record) -> usize {
        if self.settings.wrap {
            wrapped_rows(&record.text, self.viewport_width.get().max(1)).max(1)
        } else {
            1
        }
    }
    pub fn display_len(&self) -> usize {
        self.visible()
            .iter()
            .map(|record| self.row_count(record))
            .sum()
    }
    pub fn set_search(&mut self, value: String) {
        self.settings.search = value;
        self.jump(false);
    }
    pub fn set_follow(&mut self, value: bool) {
        self.settings.follow = value;
        if value {
            self.frozen = None;
        }
    }
    pub fn set_display_level(&mut self, value: Option<LogLevel>) {
        self.settings.min_level = value;
        self.top = 0;
    }
    pub fn set_memory_limit(&mut self, value: &str) -> Result<(), String> {
        let limit = value
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=100_000).contains(n))
            .ok_or_else(|| t("Enter a line limit from 1 to 100000").to_owned())?;
        self.settings.memory_lines = limit;
        self.evict();
        self.records.shrink_to_fit();
        self.status = t("Log memory limit updated").into();
        Ok(())
    }
    pub fn begin_search(&mut self) {
        if self.browsing() {
            self.settings.mode = Mode::Search(self.settings.search.clone());
        }
    }
    pub fn find_again(&mut self, backwards: bool) {
        self.jump(backwards);
    }

    pub fn key(&mut self, key: KeyEvent) -> Command {
        // Only plain/Shift text, Ctrl-U inside inputs, and Ctrl-D/Ctrl-U paging belong to logs.
        // Modified application shortcuts must not become plain log actions.
        if key.kind == KeyEventKind::Release
            || !matches!(
                key.modifiers,
                KeyModifiers::NONE | KeyModifiers::SHIFT | KeyModifiers::CONTROL
            )
            || (key.modifiers == KeyModifiers::CONTROL
                && !matches!(key.code, KeyCode::Char('d' | 'u')))
        {
            return Command::None;
        }
        if key.modifiers == KeyModifiers::CONTROL
            && !self.accepts_text_input()
            && !matches!(key.code, KeyCode::Char('d' | 'u'))
        {
            return Command::None;
        }
        if !self.capture_supported && matches!(self.settings.mode, Mode::CaptureLevel(_)) {
            self.cancel_input();
            return Command::None;
        }
        if self.browsing() && key.code == KeyCode::F(3) {
            self.jump(key.modifiers.contains(KeyModifiers::SHIFT));
            return Command::None;
        }
        match &mut self.settings.mode {
            Mode::Filter(input) | Mode::Search(input) | Mode::MemoryLimit(input) => {
                match key.code {
                    KeyCode::Esc => self.cancel_input(),
                    KeyCode::Backspace => {
                        input.pop();
                    }
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        input.clear()
                    }
                    KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                        input.push(c)
                    }
                    KeyCode::Enter => {
                        if let Mode::MemoryLimit(input) = &self.settings.mode {
                            match input.parse::<usize>() {
                                Ok(value) if (1..=100_000).contains(&value) => {}
                                _ => {
                                    self.status = t("Enter a line limit from 1 to 100000").into();
                                    return Command::None;
                                }
                            }
                        }
                        let mode = std::mem::take(&mut self.settings.mode);
                        match mode {
                            Mode::Filter(text) => {
                                self.settings.filter = text;
                                self.top = 0;
                            }
                            Mode::Search(text) => {
                                self.settings.search = text;
                                self.jump(false);
                            }
                            Mode::MemoryLimit(text) => {
                                self.settings.memory_lines = text.parse().unwrap();
                                self.evict();
                                self.records.shrink_to_fit();
                                self.status = t("Log memory limit updated").into();
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
                return Command::None;
            }
            Mode::DisplayLevel(_) | Mode::CaptureLevel(_) => {
                let display = matches!(self.settings.mode, Mode::DisplayLevel(_));
                let (Mode::DisplayLevel(selected) | Mode::CaptureLevel(selected)) =
                    &mut self.settings.mode
                else {
                    unreachable!()
                };
                let max = LogLevel::ALL.len() - usize::from(!display);
                match key.code {
                    KeyCode::Esc => self.cancel_input(),
                    KeyCode::Up | KeyCode::Char('k') => *selected = selected.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => *selected = (*selected + 1).min(max),
                    KeyCode::Enter => {
                        let selected = (*selected).min(max);
                        if display {
                            self.settings.min_level = if selected == 0 {
                                None
                            } else {
                                Some(LogLevel::ALL[selected - 1])
                            };
                            self.settings.mode = Mode::Browse;
                            self.top = 0;
                        } else {
                            return Command::Capture(LogLevel::ALL[selected]);
                        }
                    }
                    _ => {}
                }
                return Command::None;
            }
            Mode::Session(selected) => {
                let max = self.sessions.len().saturating_sub(1);
                match key.code {
                    KeyCode::Esc => self.cancel_input(),
                    KeyCode::Up | KeyCode::Char('k') => *selected = selected.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => *selected = (*selected + 1).min(max),
                    KeyCode::Enter => {
                        let selected = (*selected).min(max);
                        self.settings.mode = Mode::Browse;
                        return self.select_session(selected);
                    }
                    _ => {}
                }
                return Command::None;
            }
            Mode::Browse => {}
        }
        let mut code = key.code;
        if code == KeyCode::Char('g') && key.modifiers.is_empty() {
            if std::mem::take(&mut self.vim_g) {
                code = KeyCode::Home;
            } else {
                self.vim_g = true;
                return Command::None;
            }
        } else {
            self.vim_g = false;
        }
        code = match code {
            KeyCode::Char('j') if key.modifiers.is_empty() => KeyCode::Down,
            KeyCode::Char('k') if key.modifiers.is_empty() => KeyCode::Up,
            KeyCode::Char('h') if key.modifiers.is_empty() => KeyCode::Left,
            KeyCode::Char('l') if key.modifiers.is_empty() => KeyCode::Right,
            KeyCode::Char('G') => KeyCode::End,
            KeyCode::Char('d') if key.modifiers == KeyModifiers::CONTROL => KeyCode::PageDown,
            KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => KeyCode::PageUp,
            other => other,
        };
        match code {
            KeyCode::Esc => return Command::Close,
            KeyCode::Char('r') => return Command::Reconnect,
            KeyCode::Char('w') => {
                self.settings.wrap = !self.settings.wrap;
                self.horizontal = 0;
                self.top = 0;
            }
            KeyCode::Char('/') => self.settings.mode = Mode::Search(self.settings.search.clone()),
            KeyCode::Char('f') => self.settings.mode = Mode::Filter(self.settings.filter.clone()),
            KeyCode::Char('m') => self.settings.mode = Mode::MemoryLimit(String::new()),
            KeyCode::Char('s') if !self.sessions.is_empty() => {
                self.settings.mode = Mode::Session(self.selected_session_index())
            }
            KeyCode::Char('v') => {
                self.settings.mode = Mode::DisplayLevel(
                    self.settings
                        .min_level
                        .map(|l| l.severity() as usize + 1)
                        .unwrap_or(0),
                )
            }
            KeyCode::Char('L') if self.capture_supported => {
                self.settings.mode = Mode::CaptureLevel(self.capture_level.severity() as usize)
            }
            KeyCode::Char('n') => self.jump(false),
            KeyCode::Char('N') => self.jump(true),
            KeyCode::Char(' ') => self.toggle_pause(),
            KeyCode::Up | KeyCode::PageUp => {
                if self.settings.follow {
                    self.top = self
                        .display_len()
                        .saturating_sub(self.viewport_height.get());
                }
                self.settings.follow = false;
                self.top = self.top.saturating_sub(if code == KeyCode::Up {
                    1
                } else {
                    self.viewport_height.get()
                });
            }
            KeyCode::Down | KeyCode::PageDown => {
                if self.settings.follow {
                    self.top = self
                        .display_len()
                        .saturating_sub(self.viewport_height.get());
                }
                self.settings.follow = false;
                self.top = (self.top
                    + if code == KeyCode::Down {
                        1
                    } else {
                        self.viewport_height.get()
                    })
                .min(self.display_len().saturating_sub(1));
            }
            KeyCode::Home => {
                self.settings.follow = false;
                self.top = 0;
            }
            KeyCode::End => {
                self.frozen = None;
                self.settings.follow = true;
            }
            KeyCode::Left => self.horizontal = self.horizontal.saturating_sub(8),
            KeyCode::Right => self.horizontal = self.horizontal.saturating_add(8),
            KeyCode::Backspace => {
                self.settings.filter.clear();
                self.settings.search.clear();
                self.settings.min_level = None;
                self.top = 0;
            }
            _ => {}
        }
        Command::None
    }
    pub fn jump(&mut self, backward: bool) {
        if self.settings.search.is_empty() {
            return;
        }
        let lines = self.visible();
        if lines.is_empty() {
            return;
        }
        let query = self.settings.search.to_lowercase();
        let at = if self.settings.follow {
            lines.len() - 1
        } else {
            let mut offset = 0;
            lines
                .iter()
                .position(|record| {
                    offset += self.row_count(record);
                    offset > self.top
                })
                .unwrap_or(lines.len() - 1)
        };
        let found = (1..=lines.len())
            .map(|step| {
                if backward {
                    (at + lines.len() - step % lines.len()) % lines.len()
                } else {
                    (at + step) % lines.len()
                }
            })
            .find(|i| lines[*i].text.to_lowercase().contains(&query));
        if let Some(found) = found {
            self.top = lines
                .iter()
                .take(found)
                .map(|record| self.row_count(record))
                .sum();
            self.settings.follow = false;
        }
    }
}
pub fn detect_level(text: &str) -> Option<LogLevel> {
    text.split_whitespace().take(4).find_map(|word| {
        word.trim_matches(|c: char| !c.is_ascii_alphabetic())
            .parse()
            .ok()
    })
}
pub fn strip_ansi(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.next() {
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\x07' || c == '\x1b' && chars.peek() == Some(&'\\') {
                            if c == '\x1b' {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else if c == '\t' {
            out.push_str("    ");
        } else if !c.is_control() {
            out.push(c);
        }
    }
    out
}

/// Count word-wrapped display rows without tying the log model to a renderer.
/// Whitespace is retained, with spaces at a wrapping boundary consumed by the
/// preceding row; zero-width graphemes and non-breaking spaces keep their width.
pub fn wrapped_rows(text: &str, width: u16) -> usize {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;
    let limit = usize::from(width.max(1));
    text.lines()
        .map(|line| {
            let (mut rows, mut line_len, mut line_width, mut word_len, mut word_width) =
                (0, 0, 0, 0, 0);
            let mut whitespace = VecDeque::new();
            let mut whitespace_width = 0;
            let mut previous_word = false;
            for symbol in line.graphemes(true) {
                let space = symbol == "\u{200b}"
                    || (symbol.chars().all(char::is_whitespace) && symbol != "\u{a0}");
                let symbol_width = symbol.width();
                if symbol_width > limit {
                    continue;
                }
                if (previous_word && space)
                    || (line_len == 0 && word_width + whitespace_width + symbol_width > limit)
                {
                    line_len += whitespace.len() + word_len;
                    line_width += whitespace_width + word_width;
                    whitespace.clear();
                    whitespace_width = 0;
                    word_len = 0;
                    word_width = 0;
                }
                if line_width >= limit
                    || (symbol_width > 0 && line_width + whitespace_width + word_width >= limit)
                {
                    let mut remaining = limit.saturating_sub(line_width);
                    rows += 1;
                    line_len = 0;
                    line_width = 0;
                    while let Some(&w) = whitespace.front() {
                        if w > remaining {
                            break;
                        }
                        whitespace_width -= w;
                        remaining -= w;
                        whitespace.pop_front();
                    }
                    if space && whitespace.is_empty() {
                        continue;
                    }
                }
                if space {
                    whitespace_width += symbol_width;
                    whitespace.push_back(symbol_width);
                } else {
                    word_width += symbol_width;
                    word_len += 1;
                }
                previous_word = !space;
            }
            if line_len == 0 && word_len == 0 && !whitespace.is_empty() {
                rows += 1;
            }
            line_len += whitespace.len() + word_len;
            if line_len > 0 {
                rows += 1;
            }
            rows.max(1)
        })
        .sum::<usize>()
        .max(1)
}

#[cfg(test)]
#[path = "test/logs_test.rs"]
mod tests;

impl crate::client::state::Client {
    pub fn log_viewer(&self, frontend: bool) -> Option<&Viewer> {
        if frontend {
            self.tui_viewer.as_ref()
        } else {
            self.viewer.as_ref()
        }
    }
    pub fn frontend_log_command(&mut self, command: Command) -> crate::client::state::Input {
        let Some(viewer) = &self.tui_viewer else {
            return crate::client::state::Input::Idle;
        };
        let name = viewer.name.clone();
        match command {
            Command::Close => {
                let viewer = self.tui_viewer.take().unwrap();
                self.log_settings.insert(name, viewer.settings);
                self.active_log = None;
                self.overlays.overlay_epoch = self.overlays.overlay_epoch.wrapping_add(1);
            }
            Command::Reconnect => {
                return crate::client::state::Input::Run(Action::Logs(name), None)
            }
            Command::Session(session) => {
                let mut settings = viewer.settings.clone();
                settings.session = session;
                self.log_settings.insert(name.clone(), settings);
                return crate::client::state::Input::Run(Action::Logs(name), None);
            }
            Command::Capture(level) if viewer.capture_supported => {
                return crate::client::state::Input::Run(Action::SetLogLevel { name, level }, None)
            }
            _ => {}
        }
        crate::client::state::Input::Idle
    }
}

#[cfg(test)]
#[path = "test/observability_test.rs"]
mod observability_tests;

/// Local start time of a session, `YYYY-MM-DD HH:MM:SS`.
pub fn session_time(started_ms: u64) -> String {
    let ms = i64::try_from(started_ms).unwrap_or(0);
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|time| {
            time.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| started_ms.to_string())
}
