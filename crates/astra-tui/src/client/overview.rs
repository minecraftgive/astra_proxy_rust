//! Semantic overview state and expiring notices shared by every frontend.
use crate::client::{i18n::t, protocol::Row, state::Client, tr};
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
        let row = self.active_core();
        let snapshot = self.live();
        let (chain, delay_ms, alive) = snapshot
            .map(crate::client::live::exit_chain)
            .unwrap_or_default();
        let connected = row.is_some_and(|row| row.pid.is_some());
        let mode = snapshot.map(|snapshot| snapshot.mode);
        let exit = chain.last();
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
                .map(|row| crate::client::format::duration(row.uptime))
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
        use crate::client::exit_probe::Latency;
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
        let Some(row) = self.active_core() else {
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
                    "Core stopped unexpectedly ({}) · 6 logs · e edit · c retry",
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
        if row.pid.is_some() && !self.runtime.error.is_empty() {
            notices.push((Severity::Error, self.runtime.error.clone()));
        }
        if !self.runtime.manager_error.is_empty()
            && self.runtime.manager_error != self.runtime.error
        {
            notices.push((Severity::Error, self.runtime.manager_error.clone()));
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
        if self.page == crate::client::navigation::HOME {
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

    pub fn trigger_dual_exit_probe(&mut self) -> crate::client::state::Input {
        let Some(name) = self.active_core().map(|r| r.instance.name.clone()) else {
            return crate::client::state::Input::Idle;
        };
        crate::client::state::Input::Run(
            crate::client::protocol::Action::DualExitProbe {
                name,
                force_refresh: true,
            },
            None,
        )
    }

    pub fn cycle_mode(&mut self) -> crate::client::state::Input {
        use astra_model::runtime::{Command, Mode};
        let Some(snapshot) = self.live() else {
            return crate::client::state::Input::Idle;
        };
        let previous_mode = snapshot.mode;
        let next_mode = match previous_mode {
            Mode::Rule => Mode::Global,
            Mode::Global => Mode::Direct,
            Mode::Direct => Mode::Rule,
        };
        let instance = self.runtime.instance.clone();
        if !instance.is_empty() {
            self.record_transient_undo(
                format!(
                    "已切换路由模式为 {}",
                    match next_mode {
                        Mode::Rule => "规则模式",
                        Mode::Global => "全局代理",
                        Mode::Direct => "全局直连",
                    }
                ),
                crate::client::undo::InverseRuntimeOp::SetMode {
                    instance,
                    previous_mode,
                },
            );
        }
        self.runtime_action(Command::SetMode(next_mode))
    }

    fn current_takeover(&self, instance: &str) -> crate::client::protocol::InboundTakeover {
        if let Some(snapshot) = self.live() {
            crate::client::protocol::InboundTakeover {
                system_proxy: snapshot.system_proxy,
                tun: snapshot.tun,
                allow_lan: snapshot.allow_lan,
            }
        } else {
            self.details
                .get(instance)
                .and_then(|d| d.inbound_takeover)
                .unwrap_or_default()
        }
    }

    pub fn toggle_inbound_system_proxy(&mut self) -> crate::client::state::Input {
        use astra_model::runtime::Command;
        let Some(row) = self.active_core() else {
            return crate::client::state::Input::Idle;
        };
        let instance = row.instance.name.clone();
        let previous = self.current_takeover(&instance);
        let next = !previous.system_proxy;
        self.record_transient_undo(
            if next {
                "已开启系统代理"
            } else {
                "已关闭系统代理"
            },
            crate::client::undo::InverseRuntimeOp::InboundTakeover {
                instance,
                command: Command::SystemProxy(previous.system_proxy),
                previous,
            },
        );
        self.runtime_action(Command::SystemProxy(next))
    }

    pub fn toggle_inbound_tun(&mut self) -> crate::client::state::Input {
        use astra_model::runtime::Command;
        let Some(row) = self.active_core() else {
            return crate::client::state::Input::Idle;
        };
        let instance = row.instance.name.clone();
        let previous = self.current_takeover(&instance);
        let next = !previous.tun;
        self.record_transient_undo(
            if next {
                "已开启 TUN 模式"
            } else {
                "已关闭 TUN 模式"
            },
            crate::client::undo::InverseRuntimeOp::InboundTakeover {
                instance,
                command: Command::Tun(previous.tun),
                previous,
            },
        );
        self.runtime_action(Command::Tun(next))
    }

    pub fn toggle_inbound_allow_lan(&mut self) -> crate::client::state::Input {
        use astra_model::runtime::Command;
        let Some(row) = self.active_core() else {
            return crate::client::state::Input::Idle;
        };
        let instance = row.instance.name.clone();
        let previous = self.current_takeover(&instance);
        let next = !previous.allow_lan;
        self.record_transient_undo(
            if next {
                "已允许局域网连接"
            } else {
                "已关闭局域网连接"
            },
            crate::client::undo::InverseRuntimeOp::InboundTakeover {
                instance,
                command: Command::AllowLan(previous.allow_lan),
                previous,
            },
        );
        self.runtime_action(Command::AllowLan(next))
    }

    pub fn apply_remedy(
        &mut self,
        remedy: crate::client::protocol::Remedy,
    ) -> crate::client::state::Input {
        use crate::client::protocol::{Action, Remedy};
        use crate::client::state::Input;
        match remedy {
            Remedy::ReallocatePort {
                instance,
                listener,
                suggested_port,
                ..
            } => Input::Run(
                Action::ReallocatePortAndConnect {
                    name: instance,
                    listener,
                    port: suggested_port,
                },
                None,
            ),
            Remedy::ElevateTun { instance } => {
                let expected_pid = self
                    .rows
                    .iter()
                    .find(|r| r.instance.name == instance)
                    .and_then(|r| r.pid);
                Input::Run(
                    Action::PrepareElevation {
                        name: instance,
                        expected_pid,
                    },
                    None,
                )
            }
            Remedy::ForceTakeover { instance, .. } => Input::Run(
                Action::ActivateProfile {
                    name: instance,
                    force: true,
                },
                None,
            ),
            Remedy::ClearDiagnosticLatch => Input::Run(Action::ClearLatch, None),
        }
    }
}
