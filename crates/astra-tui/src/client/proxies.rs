//! View model for `2:节点 (Proxies)`: subviews, sorting, group testing, and chain editor.
use astra_model::runtime::{Group, Member};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProxiesSubview {
    #[default]
    Groups,
    Nodes,
}

impl ProxiesSubview {
    pub fn next(self) -> Self {
        match self {
            Self::Groups => Self::Nodes,
            Self::Nodes => Self::Groups,
        }
    }
    pub fn prev(self) -> Self {
        self.next()
    }
    pub fn index(self) -> usize {
        match self {
            Self::Groups => 0,
            Self::Nodes => 1,
        }
    }
    pub fn from_index(idx: usize) -> Self {
        if idx == 1 {
            Self::Nodes
        } else {
            Self::Groups
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProxySortOrder {
    #[default]
    Default,
    LatencyAsc,
    NameAsc,
}

impl ProxySortOrder {
    pub fn next(self) -> Self {
        match self {
            Self::Default => Self::LatencyAsc,
            Self::LatencyAsc => Self::NameAsc,
            Self::NameAsc => Self::Default,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "默认",
            Self::LatencyAsc => "延迟",
            Self::NameAsc => "名称",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct GroupTestProgress {
    pub group: String,
    pub current: Option<usize>,
    pub total: Option<usize>,
    pub detail: String,
    pub active: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ChainEditorState {
    pub open: bool,
    pub group: String,
    /// `(node_name, protocol)` pairs in hop order (hop 0 = first hop).
    pub hops: Vec<(String, String)>,
    pub selected_hop: usize,
    pub validation_error: Option<String>,
}

/// Returns true when the protocol is QUIC-based (Hysteria2, TUIC, QUIC) and must stay at hop 1.
pub fn is_quic_protocol(protocol: &str) -> bool {
    matches!(
        protocol.trim().to_ascii_lowercase().as_str(),
        "hysteria2" | "hy2" | "tuic" | "quic"
    )
}

/// Enforces that QUIC-based hops are only permitted at hop index 0 (第 1 跳).
pub fn validate_chain_hops(hops: &[(String, String)]) -> Result<(), String> {
    for (idx, (name, protocol)) in hops.iter().enumerate() {
        if idx > 0 && is_quic_protocol(protocol) {
            return Err(format!(
                "协议约束: 基于 QUIC 的节点 \"{name}\" ({protocol}) 仅允许作为第 1 跳"
            ));
        }
    }
    Ok(())
}

impl ChainEditorState {
    pub fn open_for(&mut self, group: impl Into<String>, hops: Vec<(String, String)>) {
        self.open = true;
        self.group = group.into();
        self.hops = hops;
        self.selected_hop = 0;
        self.validation_error = validate_chain_hops(&self.hops).err();
    }

    pub fn close(&mut self) {
        self.open = false;
        self.validation_error = None;
    }

    pub fn move_up(&mut self) -> bool {
        if self.selected_hop == 0 || self.selected_hop >= self.hops.len() {
            return false;
        }
        self.hops.swap(self.selected_hop - 1, self.selected_hop);
        self.selected_hop -= 1;
        self.validation_error = validate_chain_hops(&self.hops).err();
        true
    }

    pub fn move_down(&mut self) -> bool {
        if self.selected_hop + 1 >= self.hops.len() {
            return false;
        }
        self.hops.swap(self.selected_hop, self.selected_hop + 1);
        self.selected_hop += 1;
        self.validation_error = validate_chain_hops(&self.hops).err();
        true
    }

    pub fn hop_names(&self) -> Vec<String> {
        self.hops.iter().map(|(name, _)| name.clone()).collect()
    }
}

#[derive(Debug, Clone, Default)]
pub struct ProxiesState {
    pub subview: ProxiesSubview,
    pub sort: ProxySortOrder,
    pub auto_select_enabled: bool,
    pub member_selection: usize,
    pub source_selection: usize,
    pub filter: String,
    pub filtering: bool,
    pub test_progress: Option<GroupTestProgress>,
    pub chain_editor: ChainEditorState,
}

impl ProxiesState {
    pub fn toggle_subview(&mut self) {
        self.subview = self.subview.next();
    }

    pub fn cycle_sort(&mut self) {
        self.sort = self.sort.next();
    }

    pub fn sorted_members(&self, group: &Group) -> Vec<Member> {
        let query = self.filter.trim().to_ascii_lowercase();
        let mut members: Vec<Member> = group
            .members
            .iter()
            .filter(|m| query.is_empty() || m.name.to_ascii_lowercase().contains(&query))
            .cloned()
            .collect();
        match self.sort {
            ProxySortOrder::Default => {}
            ProxySortOrder::LatencyAsc => {
                members.sort_by_key(|m| {
                    let unreachable = m.alive == Some(false);
                    let delay = m.delay_ms.unwrap_or(u64::MAX);
                    (unreachable, delay, m.name.clone())
                });
            }
            ProxySortOrder::NameAsc => {
                members.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
            }
        }
        members
    }
}

impl crate::client::state::Client {
    pub fn toggle_proxies_subview(&mut self) {
        self.proxies.toggle_subview();
    }

    pub fn cycle_proxy_sort(&mut self) {
        self.proxies.cycle_sort();
    }

    pub fn select_fastest_in_selected_group(&mut self) -> crate::client::state::Input {
        let Some(group) = self.selected_proxy_group().cloned() else {
            return crate::client::state::Input::Idle;
        };
        let previous = group.selected.clone();
        let instance = self.runtime.instance.clone();
        if let Some(prev) = previous {
            self.record_transient_undo(
                format!("已切换 {} 至最低延迟节点", group.name),
                crate::client::undo::InverseRuntimeOp::Select {
                    instance,
                    group: group.name.clone(),
                    previous_member: prev,
                },
            );
        }
        self.proxies.auto_select_enabled = true;
        self.runtime_action(astra_model::runtime::Command::SelectFastest { group: group.name })
    }

    pub fn test_selected_proxy_node(&mut self) -> crate::client::state::Input {
        let Some(group) = self.selected_proxy_group().cloned() else {
            return crate::client::state::Input::Idle;
        };
        let members = self.proxies.sorted_members(&group);
        let Some(member) = members.get(self.proxies.member_selection) else {
            return crate::client::state::Input::Idle;
        };
        self.runtime_action(astra_model::runtime::Command::TestNode {
            group: Some(group.name),
            node: member.name.clone(),
        })
    }

    pub fn test_selected_group_with_progress(&mut self) -> crate::client::state::Input {
        let Some((name, expected_pid)) = self
            .active_core()
            .map(|row| (row.instance.name.clone(), row.pid))
        else {
            return crate::client::state::Input::Idle;
        };
        let Some((group_name, total)) = self
            .selected_proxy_group()
            .map(|group| (group.name.clone(), group.members.len()))
        else {
            return crate::client::state::Input::Idle;
        };
        self.proxies.test_progress = Some(GroupTestProgress {
            group: group_name.clone(),
            current: Some(0),
            total: Some(total),
            detail: "正在测速…".into(),
            active: true,
        });
        crate::client::state::Input::Run(
            crate::client::protocol::Action::TestGroupProgress {
                name,
                group: group_name,
                expected_pid,
            },
            None,
        )
    }

    pub fn open_chain_editor(&mut self) {
        let Some(group) = self.selected_proxy_group().cloned() else {
            return;
        };
        let hops = self
            .runtime
            .telemetry
            .as_ref()
            .and_then(|t| t.chains.as_ref())
            .and_then(|chains| chains.previews.get(&group.name))
            .map(|path| {
                path.hops
                    .iter()
                    .map(|h| (h.name.clone(), h.protocol.clone()))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_else(|| {
                group
                    .selected
                    .iter()
                    .map(|name| (name.clone(), String::new()))
                    .collect()
            });
        self.proxies.chain_editor.open_for(group.name, hops);
    }

    pub fn apply_chain_editor(&mut self) -> crate::client::state::Input {
        if let Err(error) = validate_chain_hops(&self.proxies.chain_editor.hops) {
            self.proxies.chain_editor.validation_error = Some(error.clone());
            self.notify_error(error);
            return crate::client::state::Input::Idle;
        }
        let group = self.proxies.chain_editor.group.clone();
        let members = self.proxies.chain_editor.hop_names();
        let previous_members = self
            .runtime
            .telemetry
            .as_ref()
            .and_then(|t| t.chains.as_ref())
            .and_then(|chains| chains.previews.get(&group))
            .map(|path| path.hops.iter().map(|h| h.name.clone()).collect::<Vec<_>>());
        let instance = self.runtime.instance.clone();
        self.proxies.chain_editor.close();
        if !instance.is_empty() {
            self.record_transient_undo(
                format!("已更新 {group} 链式跳点顺序"),
                crate::client::undo::InverseRuntimeOp::SetChain {
                    instance,
                    group: group.clone(),
                    previous_members,
                },
            );
        }
        self.runtime_action(astra_model::runtime::Command::SetChain {
            group,
            members: (!members.is_empty()).then_some(members),
        })
    }
}

