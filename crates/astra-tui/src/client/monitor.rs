//! Rendering-free monitor history, sampling and keyboard controls.
use crate::client::{core_link, i18n::t};
use anyhow::{Context, Result};
use astra_ipc::management::v2::MonitorSnapshot;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use futures_util::FutureExt;
use std::{
    collections::VecDeque,
    path::PathBuf,
    time::{Duration, Instant},
};
use tokio::task::JoinHandle;
pub const LIMIT: usize = 120;
pub const INTERVAL: Duration = Duration::from_secs(1);

pub struct Sample {
    pub snapshot: MonitorSnapshot,
    pub rates: [Option<f64>; 2],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MonitorRange {
    #[default]
    Sec60,
    Min5,
    Hour1,
}

impl MonitorRange {
    pub fn next(self) -> Self {
        match self {
            Self::Sec60 => Self::Min5,
            Self::Min5 => Self::Hour1,
            Self::Hour1 => Self::Sec60,
        }
    }
    pub fn prev(self) -> Self {
        match self {
            Self::Sec60 => Self::Hour1,
            Self::Min5 => Self::Sec60,
            Self::Hour1 => Self::Min5,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Sec60 => "60s",
            Self::Min5 => "5m",
            Self::Hour1 => "1h",
        }
    }
    pub fn sample_limit(self) -> usize {
        match self {
            Self::Sec60 => 60,
            Self::Min5 => 300,
            Self::Hour1 => 3600,
        }
    }
}

pub struct View {
    pub notify: std::sync::Arc<tokio::sync::Notify>,
    pub name: String,
    pub pid: Option<u32>,
    pub boot_id: Option<String>,
    pub control_socket: Option<PathBuf>,
    pub samples: VecDeque<Sample>,
    pub baseline: Option<MonitorSnapshot>,
    pub pending: Option<JoinHandle<Result<MonitorSnapshot>>>,
    pub next: Instant,
    pub paused: bool,
    pub range: MonitorRange,
    pub error: Option<String>,
    pub scroll: u16,
    pub max_scroll: u16,
}

impl Drop for View {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl View {
    pub fn with_notify(mut self, notify: std::sync::Arc<tokio::sync::Notify>) -> Self {
        self.notify = notify;
        self
    }
    pub fn with_target(
        mut self,
        pid: Option<u32>,
        control_socket: Option<PathBuf>,
    ) -> Self {
        self.pid = pid;
        self.control_socket = control_socket;
        self
    }
    pub fn with_boot_id(mut self, boot_id: Option<String>) -> Self {
        self.boot_id = boot_id;
        self
    }
    pub fn new(name: String) -> Self {
        Self {
            name,
            pid: None,
            boot_id: None,
            control_socket: None,
            notify: Default::default(),
            samples: VecDeque::new(),
            baseline: None,
            pending: None,
            next: Instant::now(),
            paused: false,
            range: MonitorRange::Sec60,
            error: None,
            scroll: 0,
            max_scroll: 0,
        }
    }

    pub fn cancel(&mut self) {
        if let Some(pending) = self.pending.take() {
            pending.abort();
        }
    }

    pub fn key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        match key.code {
            KeyCode::Char('d') if ctrl => {
                self.scroll = self.scroll.saturating_add(10).min(self.max_scroll)
            }
            KeyCode::Char('u') if ctrl => self.scroll = self.scroll.saturating_sub(10),
            KeyCode::Char(' ') => self.set_paused(!self.paused),
            KeyCode::Char('c') => self.clear(),
            KeyCode::Down | KeyCode::Char('j') => {
                self.scroll = self.scroll.saturating_add(1).min(self.max_scroll)
            }
            KeyCode::Up | KeyCode::Char('k') => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::PageDown => self.scroll = self.scroll.saturating_add(10).min(self.max_scroll),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(10),
            KeyCode::Home => self.scroll = 0,
            KeyCode::End | KeyCode::Char('G') => self.scroll = self.max_scroll,
            _ => {}
        }
    }
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        self.cancel();
        self.baseline = None;
        self.next = Instant::now();
    }
    pub fn clear(&mut self) {
        self.cancel();
        self.samples.clear();
        self.baseline = None;
        self.error = None;
        self.scroll = 0;
        self.next = Instant::now();
    }

    pub async fn poll(&mut self, socket: &std::path::Path) -> bool {
        self.poll_ready(socket)
    }
    pub fn poll_ready(&mut self, socket: &std::path::Path) -> bool {
        let mut changed = false;
        if self.pending.as_ref().is_some_and(|task| task.is_finished()) {
            let result = self
                .pending
                .take()
                .unwrap()
                .now_or_never()
                .expect("finished monitor task");
            match result {
                Ok(Ok(snapshot)) => self.accept(snapshot),
                result => {
                    self.error = Some(match result {
                        Ok(Err(error)) => format!("{error:#}"),
                        Err(error) => error.to_string(),
                        _ => unreachable!(),
                    });
                    self.baseline = None;
                }
            }
            self.next = Instant::now() + INTERVAL;
            changed = true;
        }
        if !self.paused && self.pending.is_none() && Instant::now() >= self.next {
            let socket = socket.to_owned();
            let name = self.name.clone();
            let pid = self.pid;
            let boot_id = self.boot_id.clone();
            let control_socket = self.control_socket.clone();
            let notify = self.notify.clone();
            self.pending = Some(tokio::spawn(async move {
                let result = tokio::time::timeout(Duration::from_secs(5), async {
                    let (pid, boot_id, control_socket) = if control_socket.is_none()
                        && pid.is_some()
                        && !socket.as_os_str().is_empty()
                    {
                        let snapshot = crate::client::protocol::instances(&socket).await?;
                        let row = snapshot.rows.iter().find(|r| r.instance.name == name);
                        let row_pid = row.and_then(|r| r.pid);
                        let details = snapshot
                            .details
                            .and_then(|mut map| map.remove(&name));
                        let sock = details.as_ref().and_then(|d| d.control_socket.clone());
                        let boot = details.and_then(|d| d.boot_id);
                        (row_pid, boot, sock)
                    } else {
                        (pid, boot_id, control_socket)
                    };
                    core_link::monitor_snapshot(
                        &name,
                        pid,
                        boot_id.as_deref(),
                        control_socket.as_deref(),
                    )
                    .await
                })
                .await
                .context("Monitor request timed out")?;
                notify.notify_one();
                result
            }));
        }
        changed
    }

    pub fn accept(&mut self, snapshot: MonitorSnapshot) {
        if snapshot.instance != self.name {
            self.error = Some(t("Monitor response belongs to another instance").into());
            self.baseline = None;
            return;
        }
        if self.samples.back().is_some_and(|sample| {
            sample.snapshot.pid != snapshot.pid
                || snapshot.uptime_secs < sample.snapshot.uptime_secs
        }) {
            self.samples.clear();
            self.baseline = None;
        }
        self.error = snapshot.error.clone();
        let rates = self
            .baseline
            .as_ref()
            .map(|previous| rates(previous, &snapshot))
            .unwrap_or([None; 2]);
        self.baseline = if snapshot.error.is_none() && snapshot.pid.is_some() {
            Some(snapshot.clone())
        } else {
            None
        };
        self.samples.push_back(Sample { snapshot, rates });
        while self.samples.len() > LIMIT {
            self.samples.pop_front();
        }
    }
}

/// Completed includes successful and failed operations; cancelled work is
/// excluded from both duration and completion. Keep integer precision before
/// formatting milliseconds to three decimal places (whole microseconds).
pub fn mean_duration_ms(
    metric: &astra_model::monitor::Metric,
    metrics: &[astra_model::monitor::Metric],
) -> Option<String> {
    use astra_model::monitor::MetricKind;
    if metric.kind != MetricKind::Counter || metric.unit != "us" {
        return None;
    }
    let prefix = metric.name.strip_suffix(".duration_us")?;
    let completed_name = format!("{prefix}.completed");
    let completed = metrics.iter().find(|candidate| {
        candidate.name == completed_name
            && candidate.kind == MetricKind::Counter
            && candidate.unit == "count"
    })?;
    let count = u128::from(completed.value);
    if count == 0 {
        return None;
    }
    let mean_us = u128::from(metric.value) / count;
    Some(format!("{}.{:03} ms", mean_us / 1000, mean_us % 1000))
}

pub fn rates(previous: &MonitorSnapshot, current: &MonitorSnapshot) -> [Option<f64>; 2] {
    if previous.instance != current.instance
        || previous.pid != current.pid
        || current.pid.is_none()
        || previous.error.is_some()
        || current.error.is_some()
        || current.uptime_secs < previous.uptime_secs
    {
        return [None; 2];
    }
    let elapsed = current
        .sampled_at_ms
        .checked_sub(previous.sampled_at_ms)
        .filter(|ms| *ms > 0);
    let rate = |old: Option<u64>, new: Option<u64>| {
        let delta = new?.checked_sub(old?)?;
        Some(delta as f64 * 1000.0 / elapsed? as f64)
    };
    [
        rate(previous.upload_bytes, current.upload_bytes),
        rate(previous.download_bytes, current.download_bytes),
    ]
}

pub fn bytes(value: Option<f64>) -> String {
    crate::client::format::format_bytes_opt(value)
}

pub fn trend(values: &[Option<f64>], width: usize) -> String {
    let visible = &values[values.len().saturating_sub(width)..];
    let max = visible
        .iter()
        .flatten()
        .copied()
        .filter(|v| v.is_finite())
        .fold(0.0, f64::max);
    let levels = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    visible
        .iter()
        .map(|value| match value {
            Some(value) if value.is_finite() && *value >= 0.0 => {
                levels[if max > 0.0 {
                    (value / max * 7.0).round().clamp(0.0, 7.0) as usize
                } else {
                    0
                }]
            }
            _ => '·',
        })
        .collect()
}

/// Shared chart samples keep unavailable readings as gaps.
#[derive(Default)]
pub struct Series {
    pub cpu: Vec<Option<f64>>,
    pub memory: Vec<Option<f64>>,
    pub virtual_memory: Vec<Option<f64>>,
    pub upload: Vec<Option<f64>>,
    pub download: Vec<Option<f64>>,
}
impl View {
    pub fn series(&self) -> Series {
        let mut series = Series::default();
        for sample in &self.samples {
            series
                .cpu
                .push(sample.snapshot.cpu_percent.filter(|n| n.is_finite()));
            series
                .memory
                .push(sample.snapshot.memory_bytes.map(|n| n as f64));
            series
                .virtual_memory
                .push(sample.snapshot.virtual_memory_bytes.map(|n| n as f64));
            series.upload.push(sample.rates[0]);
            series.download.push(sample.rates[1]);
        }
        series
    }
}
