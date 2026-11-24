//! Semantic overview state and expiring notices shared by every frontend.
use crate::{
    i18n::t,
    protocol::{Kind, Row},
    state::Client,
    tr,
};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Success,
    Warning,
    Error,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstanceState {
    Running,
    Stopped,
    Starting,
    Error,
}

pub struct Header {
    pub name: Option<String>,
    pub state: InstanceState,
    pub connected: bool,
    pub connect_label: &'static str,
    pub uptime: String,
    pub mode: Option<astra_model::runtime::Mode>,
    pub mode_label: &'static str,
    pub exit_chain: String,
    pub delay_ms: Option<u64>,
    pub alive: Option<bool>,
    /// Exit IP once a probe finds it; `—` while the "Exit IP" setting waits for one.
    pub exit_ip: Option<String>,
    /// Latest latency probe of the final exit node; pending only while the
    /// "Exit TCP latency" setting is on.
    pub exit_latency: Option<ExitLatency>,
    pub rates: [Option<u64>; 2],
}

/// The header's exit latency field, as the TUI shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitLatency {
    /// No round has finished for this node yet.
    Pending,
    Measured(u64),
    /// The latest TCP handshake through the node failed or timed out.
    Failed,
}

impl Client {
    pub fn header(&self) -> Header {
        let row = if self.kind == Kind::Server {
            self.selected()
        } else {
            self.active_proxy()
        };
        let snapshot = self.live();
        let (chain, delay_ms, alive) = snapshot.map(crate::live::exit_chain).unwrap_or_default();
        let connected = row.is_some_and(|row| row.pid.is_some());
        let mode = snapshot.map(|snapshot| snapshot.mode);
        let exit = chain.last().filter(|_| self.kind != Kind::Server);
        let (exit_ip, exit_latency) = match (row, exit) {
            (Some(row), Some(exit)) => self.exit_probe_fields(&row.instance.name, exit),
            _ => (None, None),
        };
        Header {
            name: row.map(|row| row.instance.name.clone()),
            state: row.map(indicator_state).unwrap_or(InstanceState::Stopped),
            connected,
            connect_label: t(if connected { "Disconnect" } else { "Connect" }),
            uptime: row
                .map(|row| crate::format::duration(row.uptime))
                .unwrap_or_default(),
            mode,
            mode_label: t(match mode {
                Some(astra_model::runtime::Mode::Rule) => "Rule",
                Some(astra_model::runtime::Mode::Global) => "Global",
                Some(astra_model::runtime::Mode::Direct) => "Direct",
                None => "—",
            }),
            exit_chain: chain.join(" ▸ "),
            delay_ms,
            alive,
            exit_ip,
            exit_latency,
            rates: self
                .runtime
                .rates
                .map(|rate| self.live_rates_available().then_some(rate)),
        }
    }
    /// The header's exit probe fields for `exit` in `profile`. A known result
    /// always shows: every connect and node switch probes the IP and latency
    /// once. A setting that is on also keeps its field's place (`—`) while
    /// nothing has been measured yet.
    pub fn exit_probe_fields(
        &self,
        profile: &str,
        exit: &str,
    ) -> (Option<String>, Option<ExitLatency>) {
        use crate::exit_probe::Latency;
        let ip = self
            .exit_ip(profile, exit)
            .map(|ip| ip.to_string())
            .or_else(|| self.preferences.exit_ip.then(|| "—".to_owned()));
        let latency = match self.runtime.exit_probe.latency(profile, exit) {
            Some(Latency::Measured(ms)) => Some(ExitLatency::Measured(ms)),
            Some(Latency::Failed) => Some(ExitLatency::Failed),
            None => self
                .preferences
                .exit_latency
                .then_some(ExitLatency::Pending),
        };
        (ip, latency)
    }
    pub fn toggle_current(&mut self) -> crate::state::Input {
        if self.kind == Kind::Server {
            self.server_action(crate::intents::ServerAction::Toggle)
        } else {
            self.toggle_active()
        }
    }
}
pub fn indicator_state(row: &Row) -> InstanceState {
    if row.state == "Starting" || row.state == "Stopping" {
        InstanceState::Starting
    } else if row.state.starts_with("Unresponsive")
        || row.state.starts_with("Exited")
        || row.state.starts_with("Failed")
    {
        InstanceState::Error
    } else if row.pid.is_some() && row.state == "Running" {
        InstanceState::Running
    } else {
        InstanceState::Stopped
    }
}
impl Client {
    pub fn notices(&self) -> Vec<(Severity, String)> {
        self.overlays.notice_expiry.set(None);
        let mut notices = Vec::new();
        let Some(row) = self.active_proxy() else {
            return notices;
        };
        if let Some(notice) = self
            .details
            .get(&row.instance.name)
            .and_then(|d| d.network_recovery.as_ref())
        {
            use astra_model::recovery::RecoveryState;
            let (label, color) = match notice.state {
                RecoveryState::Recovered => ("Network settings recovered", Severity::Success),
                RecoveryState::Pending => ("Network recovery pending", Severity::Error),
                RecoveryState::Conflict => ("Network recovery conflict", Severity::Error),
            };
            let time = i64::try_from(notice.timestamp_ms)
                .ok()
                .and_then(chrono::DateTime::from_timestamp_millis)
                .map(|date| {
                    date.with_timezone(&chrono::Local)
                        .format("%Y-%m-%d %H:%M:%S %:z")
                        .to_string()
                })
                .unwrap_or_else(|| "?".into());
            notices.push((color, format!("{} · {time}", t(label))));
            notices.push((color, notice.message.clone()));
            notices.push((
                color,
                format!("{}: {}", t("Recovery record"), notice.journal.display()),
            ));
        }
        if row.state.starts_with("Exited") || row.state == "Unresponsive" {
            notices.push((
                Severity::Error,
                tr!(
                    "Core stopped unexpectedly ({}) · L logs · e edit · c retry",
                    t(&row.state)
                ),
            ));
        }
        if row.changed {
            notices.push((
                Severity::Warning,
                t("Configuration changed but not applied · r apply").into(),
            ));
        }
        if let Some(rule) = self.active_rule() {
            if rule.changed {
                notices.push((
                    Severity::Warning,
                    tr!(
                        "Rule core {} has unapplied changes · reload it in Profiles",
                        rule.instance.name
                    ),
                ));
            }
            if row.pid.is_some() && rule.pid.is_none() {
                notices.push((
                    Severity::Warning,
                    tr!(
                        "Rule core {} is not running; routed connections will fail",
                        rule.instance.name
                    ),
                ));
            }
        }
        if row.pid.is_some() && !self.runtime.error.is_empty() {
            notices.push((Severity::Error, self.runtime.error.clone()));
        }
        if self
            .details
            .get(&row.instance.name)
            .is_some_and(|d| d.config_unavailable)
        {
            notices.push((
                Severity::Error,
                t("Configuration unavailable · e edit").into(),
            ));
        }
        // Successes and warnings recede after 15 seconds; errors stay until fixed.
        let now = Instant::now();
        let mut seen = self.overlays.notice_since.borrow_mut();
        seen.retain(|message, _| notices.iter().any(|(_, text)| text == message));
        notices.retain(|(color, message)| {
            if !matches!(color, Severity::Warning | Severity::Success) {
                return true;
            }
            let deadline = *seen.entry(message.clone()).or_insert(now) + Duration::from_secs(15);
            if deadline <= now {
                return false;
            }
            self.overlays.notice_expiry.set(Some(
                self.overlays
                    .notice_expiry
                    .get()
                    .map_or(deadline, |next| next.min(deadline)),
            ));
            true
        });
        notices
    }

    pub fn next_notice_expiry(&self) -> Option<Instant> {
        if self.page == crate::navigation::OVERVIEW && self.kind != Kind::Server {
            self.overlays.notice_expiry.get()
        } else {
            None
        }
    }

    pub fn expire_notices(&self) -> bool {
        if self
            .next_notice_expiry()
            .is_some_and(|deadline| deadline <= Instant::now())
        {
            // Keep first-seen times so a later redraw cannot revive expired notices.
            self.overlays.notice_expiry.set(None);
            true
        } else {
            false
        }
    }
}
