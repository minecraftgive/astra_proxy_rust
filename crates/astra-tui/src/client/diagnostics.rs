use crate::client::{i18n::t, protocol};
use astra_model::diagnostics::Event;
use astra_model::diagnostics::Report;
use crossterm::event::{KeyCode, KeyEvent};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    time::Instant,
};
use tokio::{sync::mpsc, task::JoinHandle};

pub enum Update {
    Targets(Vec<String>),
    Event(Event),
}
pub struct View {
    pub notify: std::sync::Arc<tokio::sync::Notify>,
    pub name: String,
    pub socket: PathBuf,
    pub task: Option<JoinHandle<()>>,
    pub receiver: Option<mpsc::Receiver<anyhow::Result<Update>>>,
    pub targets: Vec<String>,
    pub checked: BTreeSet<String>,
    pub cursor: usize,
    pub report: Option<Report>,
    pub error: Option<String>,
    pub loading: bool,
    pub submitted: BTreeSet<String>,
    pub active: BTreeSet<String>,
    pub tcp: BTreeMap<String, u64>,
    pub started: Option<Instant>,
    pub finished: Option<Instant>,
    pub tools: Option<crate::client::nettools::View>,
    /// Opened directly as network tools (Overview / palette): leaving tools leaves the page.
    pub tools_only: bool,
    pub closed: bool,
}
impl Drop for View {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}
impl View {
    pub fn with_notify(mut self, notify: std::sync::Arc<tokio::sync::Notify>) -> Self {
        self.notify = notify;
        self
    }
    pub fn start(socket: &Path, name: String) -> Self {
        Self::start_with_notify(socket, name, Default::default())
    }
    pub fn start_with_notify(
        socket: &Path,
        name: String,
        notify: std::sync::Arc<tokio::sync::Notify>,
    ) -> Self {
        let mut view = Self {
            notify,
            name,
            socket: socket.to_owned(),
            task: None,
            receiver: None,
            targets: vec![],
            checked: BTreeSet::new(),
            cursor: 0,
            report: None,
            error: None,
            loading: true,
            submitted: BTreeSet::new(),
            active: BTreeSet::new(),
            tcp: BTreeMap::new(),
            started: None,
            finished: None,
            tools: None,
            tools_only: false,
            closed: false,
        };
        view.request(true);
        view
    }
    pub fn request(&mut self, list: bool) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        let socket = self.socket.clone();
        let name = self.name.clone();
        let targets: Vec<String> = self
            .targets
            .iter()
            .filter(|t| self.checked.contains(*t))
            .cloned()
            .collect();
        let (sender, receiver) = mpsc::channel(64);
        if !list {
            self.submitted = self.checked.clone();
            self.active.clear();
            self.tcp.clear();
            self.started = Some(Instant::now());
            self.finished = None;
        }
        self.error = None;
        self.loading = list;
        let notify = self.notify.clone();
        self.task = Some(tokio::spawn(async move {
            let result = async {
                if list {
                    let targets = protocol::diagnostic_targets(&socket, name).await?;
                    sender.send(Ok(Update::Targets(targets))).await?;
                    notify.notify_one();
                } else {
                    stream_diagnostics(&socket, name, targets, &sender, &notify).await?;
                }
                Ok::<_, anyhow::Error>(())
            }
            .await;
            if let Err(error) = result {
                let _ = sender.send(Err(error)).await;
                notify.notify_one();
            }
        }));
        self.receiver = Some(receiver);
    }
    /// Show network tools right away; outbound choices appear once the catalog loads.
    pub fn open_tools(&mut self) {
        self.tools_only = true;
        self.open_tools_page();
    }
    pub fn open_tools_page(&mut self) {
        self.tools = Some(
            crate::client::nettools::View::new(&self.socket, self.name.clone(), &self.targets)
                .with_notify(self.notify.clone()),
        );
    }
    /// True once the page asked to be closed (Esc from directly opened tools).
    pub fn closed(&self) -> bool {
        self.closed
    }
    /// Esc belongs to the network tools sub-page while it is open.
    pub fn handles_escape(&self) -> bool {
        self.tools.is_some()
    }
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        if let Some(tools) = &mut self.tools {
            changed |= tools.poll();
        }
        let Some(mut receiver) = self.receiver.take() else {
            return changed;
        };
        loop {
            let event = receiver.try_recv();
            changed |= !matches!(&event, Err(mpsc::error::TryRecvError::Empty));
            match event {
                Ok(Ok(Update::Targets(targets))) => {
                    if let Some(tools) = &mut self.tools {
                        tools.set_outbounds(&targets);
                    }
                    self.checked = targets.iter().cloned().collect();
                    self.targets = targets;
                    self.cursor = 0;
                    self.loading = false;
                    self.task = None;
                    return changed;
                }
                Ok(Ok(Update::Event(Event::Done))) => {
                    self.finished = Some(Instant::now());
                    self.active.clear();
                    self.task = None;
                    return changed;
                }
                Ok(Ok(Update::Event(event))) => self.apply(event),
                Ok(Err(error)) => {
                    self.finished = Some(Instant::now());
                    self.error = Some(format!("{error:#}"));
                    self.active.clear();
                    self.loading = false;
                    self.task = None;
                    return changed;
                }
                Err(mpsc::error::TryRecvError::Empty) => {
                    self.receiver = Some(receiver);
                    return changed;
                }
                Err(_) => {
                    self.finished = Some(Instant::now());
                    self.error = Some(t("Diagnostics interrupted").into());
                    self.active.clear();
                    self.loading = false;
                    self.task = None;
                    return changed;
                }
            }
        }
    }
    pub fn apply(&mut self, event: Event) {
        match event {
            Event::Started {
                targets,
                url,
                running_config,
            } => {
                self.submitted = targets.into_iter().collect();
                self.report = Some(Report {
                    url,
                    running_config,
                    probes: vec![],
                });
            }
            Event::Running { outbound } => {
                self.active.insert(outbound);
            }
            Event::Connected {
                outbound,
                connect_ms,
            } => {
                self.tcp.insert(outbound, connect_ms);
            }
            Event::Finished { probe } => {
                self.active.remove(&probe.outbound);
                if let Some(ms) = probe.connect_ms {
                    self.tcp.insert(probe.outbound.clone(), ms);
                }
                if let Some(report) = &mut self.report {
                    report.probes.retain(|p| p.outbound != probe.outbound);
                    report.probes.push(probe);
                }
            }
            Event::Done => {}
        }
    }
    pub fn toggle_target(&mut self, index: usize) {
        if let Some(tag) = self.targets.get(index) {
            self.cursor = index;
            if !self.checked.remove(tag) {
                self.checked.insert(tag.clone());
            }
        }
    }
    pub fn select_all(&mut self, selected: bool) {
        self.checked = if selected {
            self.targets.iter().cloned().collect()
        } else {
            Default::default()
        };
    }
    pub fn run_selected(&mut self) {
        if self.receiver.is_some() {
            return;
        }
        if self.targets.is_empty() {
            self.request(true);
        } else if self.checked.is_empty() {
            self.error = Some(t("Select at least one node").into());
        } else {
            self.report = None;
            self.request(false);
        }
    }
    pub fn stop(&mut self) {
        if self.receiver.is_none() || self.loading {
            return;
        }
        self.finished = Some(Instant::now());
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.receiver = None;
        self.active.clear();
        self.error = Some(t("Diagnostics interrupted").into());
    }
    pub fn rows(&self) -> Vec<TargetRow> {
        self.targets
            .iter()
            .map(|tag| {
                let probe = self
                    .report
                    .as_ref()
                    .and_then(|r| r.probes.iter().find(|p| &p.outbound == tag));
                let (state, success) = if let Some(probe) = probe {
                    (
                        t(if probe.connect_ms.is_some() {
                            "Connected"
                        } else {
                            "Connection failed"
                        }),
                        Some(probe.connect_ms.is_some()),
                    )
                } else if self.receiver.is_some() && !self.loading && self.submitted.contains(tag) {
                    (
                        t(if self.tcp.contains_key(tag) {
                            "Querying exit IP…"
                        } else if self.active.contains(tag) {
                            "Testing…"
                        } else {
                            "Queued"
                        }),
                        None,
                    )
                } else {
                    ("—", None)
                };
                TargetRow {
                    name: clean(tag),
                    checked: self.checked.contains(tag),
                    state: state.into(),
                    success,
                    latency_ms: probe
                        .and_then(|p| p.connect_ms)
                        .or_else(|| self.tcp.get(tag).copied()),
                    ip: probe.and_then(|p| p.ip).map(|ip| ip.to_string()),
                    error: probe.and_then(|p| p.error.clone()),
                }
            })
            .collect()
    }
    pub fn progress(&self) -> String {
        if self.loading {
            return t("Loading nodes…").into();
        }
        let completed = self.report.as_ref().map_or(0, |r| r.probes.len());
        self.started
            .map(|start| {
                crate::client::tr!(
                    "Progress {}/{} · Running {} · Queued {} · {}s",
                    completed,
                    self.submitted.len(),
                    self.active.len(),
                    self.submitted
                        .len()
                        .saturating_sub(completed + self.active.len()),
                    self.finished
                        .unwrap_or_else(Instant::now)
                        .duration_since(start)
                        .as_secs()
                )
            })
            .unwrap_or_else(|| t("Select nodes, then press Enter to test").into())
    }
    pub fn key(&mut self, key: KeyEvent) {
        if let Some(tools) = &mut self.tools {
            if !tools.key(key) {
                self.tools = None;
                self.closed = self.tools_only;
            }
            return;
        }
        match key.code {
            KeyCode::Char('n') => self.open_tools_page(),
            KeyCode::Up | KeyCode::Char('k') => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                self.cursor = (self.cursor + 1).min(self.targets.len().saturating_sub(1))
            }
            KeyCode::PageUp => self.cursor = self.cursor.saturating_sub(10),
            KeyCode::PageDown => {
                self.cursor = (self.cursor + 10).min(self.targets.len().saturating_sub(1))
            }
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.targets.len().saturating_sub(1),
            KeyCode::Char(' ') => {
                if let Some(tag) = self.targets.get(self.cursor) {
                    if !self.checked.remove(tag) {
                        self.checked.insert(tag.clone());
                    }
                }
            }
            KeyCode::Char('a') => {
                if self.checked.len() == self.targets.len() {
                    self.checked.clear();
                } else {
                    self.checked = self.targets.iter().cloned().collect();
                }
            }
            KeyCode::Char('c') => self.checked.clear(),
            KeyCode::Char('x') if self.receiver.is_some() && !self.loading => {
                self.finished = Some(Instant::now());
                if let Some(task) = self.task.take() {
                    task.abort();
                }
                self.receiver = None;
                self.active.clear();
                self.error = Some(t("Diagnostics interrupted").into());
            }
            KeyCode::Enter | KeyCode::Char('t') if self.receiver.is_none() => {
                if self.targets.is_empty() {
                    self.request(true);
                } else if self.checked.is_empty() {
                    self.error = Some(t("Select at least one node").into());
                } else {
                    self.report = None;
                    self.request(false);
                }
            }
            _ => {}
        }
    }
}
pub fn clean(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

async fn stream_diagnostics(
    socket: &Path,
    instance: String,
    targets: Vec<String>,
    sender: &mpsc::Sender<anyhow::Result<Update>>,
    notify: &std::sync::Arc<tokio::sync::Notify>,
) -> anyhow::Result<()> {
    use protocol::v2;
    let operation_id = protocol::id();
    let operation = protocol::request(
        socket,
        v2::RequestBody::Execute {
            operation_id: operation_id.clone(),
            command: v2::Command::Diagnostics {
                instance,
                targets: Some(targets),
            },
        },
    );
    tokio::pin!(operation);
    let mut timer = tokio::time::interval(std::time::Duration::from_millis(100));
    let mut cursor = None;
    let mut seen = std::collections::HashSet::new();
    let mut last_activity = Instant::now();
    let result = loop {
        tokio::select! {
            result = &mut operation => break result?,
            _ = timer.tick() => {
                anyhow::ensure!(
                    last_activity.elapsed() <= std::time::Duration::from_secs(45),
                    "Diagnostics timed out"
                );
                if let Ok(v2::ResponseBody::Events(batch)) = protocol::query(
                    socket,
                    v2::Query::Events {
                        after: cursor.clone(),
                        limit: Some(256),
                    },
                )
                .await
                {
                    cursor = Some(batch.cursor);
                    for event in batch.events {
                        if event.operation_id.as_deref() == Some(&operation_id)
                            && event.kind == "diagnostics_event"
                        {
                            let Some(v2::EventPayload::Diagnostics(value)) = event.payload else {
                                continue;
                            };
                            let text = serde_json::to_string(&value)?;
                            if seen.insert(text) {
                                last_activity = Instant::now();
                                let event: Event = serde_json::from_value(value)?;
                                sender.send(Ok(Update::Event(event))).await?;
                                notify.notify_one();
                            }
                        }
                    }
                }
            }
        }
    };
    let v2::ResponseBody::Diagnostics(value) = result else {
        anyhow::bail!("Expected diagnostics report, received {result:?}");
    };
    let report: Report = serde_json::from_value(value)?;
    let mut events = vec![Event::Started {
        targets: report.probes.iter().map(|p| p.outbound.clone()).collect(),
        url: report.url,
        running_config: report.running_config,
    }];
    for probe in report.probes {
        if let Some(connect_ms) = probe.connect_ms {
            events.push(Event::Connected {
                outbound: probe.outbound.clone(),
                connect_ms,
            });
        }
        events.push(Event::Finished { probe });
    }
    events.push(Event::Done);
    for event in events {
        let text = serde_json::to_string(&serde_json::to_value(&event)?)?;
        if seen.insert(text) {
            sender.send(Ok(Update::Event(event))).await?;
            notify.notify_one();
        }
    }
    Ok(())
}

#[derive(Clone)]
pub struct TargetRow {
    pub name: String,
    pub checked: bool,
    pub state: String,
    pub success: Option<bool>,
    pub latency_ms: Option<u64>,
    pub ip: Option<String>,
    pub error: Option<String>,
}
