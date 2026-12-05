//! View model for `3:活动 (Activity)`: Connections / DNS / Logs subviews,
//! automatic `InspectConnection` right-pane detail, and quick top-inserted routing rules.
use astra_ipc::management::v2::RuleSpec;
use astra_model::control::ConnectionInspection;
use astra_model::runtime::Connection;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ActivitySubview {
    #[default]
    Connections,
    Dns,
    Logs,
}

impl ActivitySubview {
    pub fn next(self) -> Self {
        match self {
            Self::Connections => Self::Dns,
            Self::Dns => Self::Logs,
            Self::Logs => Self::Connections,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::Connections => Self::Logs,
            Self::Dns => Self::Connections,
            Self::Logs => Self::Dns,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum QuickRuleDimension {
    #[default]
    DomainSuffix,
    ProcessName,
}

impl QuickRuleDimension {
    pub fn toggle(self) -> Self {
        match self {
            Self::DomainSuffix => Self::ProcessName,
            Self::ProcessName => Self::DomainSuffix,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickRuleAction {
    Proxy,
    Direct,
    Reject,
}

impl QuickRuleAction {
    pub fn to_action_string(self) -> String {
        match self {
            Self::Proxy => "proxy:PROXY".into(),
            Self::Direct => "direct".into(),
            Self::Reject => "block".into(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ActivityState {
    pub subview: ActivitySubview,
    pub inspected_id: Option<u64>,
    pub inspected: Option<ConnectionInspection>,
    pub inspect_loading: bool,
    pub inspect_error: Option<String>,
    pub quick_rule_dimension: QuickRuleDimension,
}

impl ActivityState {
    pub fn clear_inspection(&mut self) {
        self.inspected_id = None;
        self.inspected = None;
        self.inspect_loading = false;
        self.inspect_error = None;
    }
}

/// Extracts an eTLD+1 style suffix (or hostname) suitable for `domain_suffix` rules.
pub fn extract_domain_suffix(host: &str) -> Option<String> {
    let host = host.trim().trim_end_matches('.');
    if host.is_empty() || host.parse::<std::net::IpAddr>().is_ok() {
        return None;
    }
    let parts: Vec<&str> = host.split('.').filter(|s| !s.is_empty()).collect();
    if parts.len() >= 2 {
        Some(format!(
            "{}.{}",
            parts[parts.len() - 2].to_ascii_lowercase(),
            parts[parts.len() - 1].to_ascii_lowercase()
        ))
    } else {
        Some(host.to_ascii_lowercase())
    }
}

pub fn quick_rule_spec(
    connection: &Connection,
    inspection: Option<&ConnectionInspection>,
    dimension: QuickRuleDimension,
    action: QuickRuleAction,
) -> Result<RuleSpec, String> {
    let action_str = action.to_action_string();
    match dimension {
        QuickRuleDimension::DomainSuffix => {
            let domain = inspection
                .and_then(|info| info.original_domain.as_deref())
                .filter(|d| !d.trim().is_empty())
                .unwrap_or(connection.host.as_str());
            if let Some(suffix) = extract_domain_suffix(domain) {
                Ok(RuleSpec {
                    kind: "domain_suffix".into(),
                    value: suffix,
                    action: action_str,
                })
            } else if let Ok(ip) = domain.parse::<std::net::IpAddr>() {
                let cidr = match ip {
                    std::net::IpAddr::V4(v4) => format!("{v4}/32"),
                    std::net::IpAddr::V6(v6) => format!("{v6}/128"),
                };
                Ok(RuleSpec {
                    kind: "ip_cidr".into(),
                    value: cidr,
                    action: action_str,
                })
            } else {
                Err("无法提取有效的域名后缀或 IP".into())
            }
        }
        QuickRuleDimension::ProcessName => {
            let process = inspection
                .and_then(|info| info.connection.process.as_ref())
                .or(connection.process.as_ref())
                .filter(|p| !p.name.trim().is_empty())
                .ok_or_else(|| "当前连接缺少进程归属信息，请按 m 切换为域名后缀".to_owned())?;
            Ok(RuleSpec {
                kind: "process_name".into(),
                value: process.name.clone(),
                action: action_str,
            })
        }
    }
}

impl crate::client::state::Client {
    pub fn set_activity_subview(&mut self, subview: ActivitySubview) -> crate::client::state::Input {
        self.activity.subview = subview;
        if subview == ActivitySubview::Logs {
            if self.viewer.is_none() {
                if let Some(name) = self.log_source() {
                    return self.open_logs(name);
                }
            }
        } else {
            self.close_viewer();
        }
        crate::client::state::Input::Idle
    }

    pub fn cycle_activity_subview(&mut self, forward: bool) -> crate::client::state::Input {
        let next = if forward {
            self.activity.subview.next()
        } else {
            self.activity.subview.prev()
        };
        self.set_activity_subview(next)
    }

    pub fn toggle_quick_rule_dimension(&mut self) {
        self.activity.quick_rule_dimension = self.activity.quick_rule_dimension.toggle();
    }

    pub fn inspect_selected_connection(&mut self) -> crate::client::state::Input {
        let Some(name) = self.active_core().map(|row| row.instance.name.clone()) else {
            return crate::client::state::Input::Idle;
        };
        let Some(id) = self.selected_connection().map(|c| c.id) else {
            self.activity.clear_inspection();
            return crate::client::state::Input::Idle;
        };
        if self.activity.inspected_id == Some(id) && (self.activity.inspect_loading || self.activity.inspected.is_some()) {
            return crate::client::state::Input::Idle;
        }
        self.activity.inspected_id = Some(id);
        self.activity.inspect_loading = true;
        self.activity.inspect_error = None;
        crate::client::state::Input::Run(
            crate::client::protocol::Action::InspectConnection {
                name,
                connection_id: id,
            },
            None,
        )
    }

    pub fn quick_create_rule(&mut self, action: QuickRuleAction) -> crate::client::state::Input {
        let Some(row) = self.active_core() else {
            return crate::client::state::Input::Idle;
        };
        let instance = row.instance.name.clone();
        let Some(conn) = self.selected_connection().cloned() else {
            self.notify_error("请先选择一条活跃连接");
            return crate::client::state::Input::Idle;
        };
        let inspection = self
            .activity
            .inspected
            .as_ref()
            .filter(|i| i.connection.id == conn.id);
        match quick_rule_spec(&conn, inspection, self.activity.quick_rule_dimension, action) {
            Ok(rule) => crate::client::state::Input::Run(
                crate::client::protocol::Action::AddRule {
                    name: instance,
                    rule,
                    position: Some(0),
                },
                None,
            ),
            Err(err) => {
                self.notify_error(err);
                crate::client::state::Input::Idle
            }
        }
    }

    pub fn jump_to_inspected_rule(&mut self) -> crate::client::state::Input {
        let rule_number = self
            .activity
            .inspected
            .as_ref()
            .and_then(|i| i.rule_number);
        let Some(number) = rule_number else {
            self.message = "当前连接未命中显式规则（使用默认兜底规则）".into();
            return crate::client::state::Input::Idle;
        };
        self.rules.subview = crate::client::rules::RulesSubview::Structured;
        self.rules.selected_rule_index = Some(number.saturating_sub(1));
        self.navigate(crate::client::navigation::RULES)
    }
}

