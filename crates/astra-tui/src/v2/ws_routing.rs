//! Workspace 3: Routing Rules, Interactive Route Simulator, and Isolated Network Diagnostics.
use crate::kit::TextInput;
use crate::v2::{
    action::{KeyOutcome, LoadedDoc, UiCommand},
    i18n::{tr, Lang},
    state::AppState,
    theme::{display_width, pad_display, truncate_display, Theme},
};
use astra_ipc::management::v2::{NetworkDiagnosticsRequest, NetworkReport, NetworkResult};
use astra_model::{
    config::{
        routing::{parse_action, RuleSpec},
        validate_routing_text,
    },
    nettool::{AddressFamily, DiagnosticContext, DnsDetail, Egress, Event, Probe, Summary},
    network_path::{PathOutcome, TraceSummary},
    network_tls::HttpDetail,
    CoreKind, Inbound, Network, ProcessInfo, RouteAction, RouteRequest, Target,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{List, ListItem, Paragraph},
    Frame,
};
use std::{
    collections::HashSet,
    net::IpAddr,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    },
};
use toml_edit::{ArrayOfTables, DocumentMut, InlineTable, Item, Table, TableLike, Value};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SubView {
    #[default]
    Rules,
    Diagnostics,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RulesFocus {
    #[default]
    RulesTable,
    SimTarget,
    SimNetwork,
    SimInbound,
    SimProcess,
    SimRun,
    DirectLocal,
    DefaultAction,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiagFocus {
    Target,
    Probe,
    DnsRecord,
    DnsServer,
    HttpMethod,
    Egress,
    Preset,
    Family,
    RunBtn,
    #[default]
    Results,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiagProbeKind {
    #[default]
    Ping,
    Tcp,
    Dns,
    Http,
    Trace,
}

impl DiagProbeKind {
    const ALL: [Self; 5] = [Self::Ping, Self::Tcp, Self::Dns, Self::Http, Self::Trace];

    fn label(self) -> &'static str {
        match self {
            Self::Ping => "Ping",
            Self::Tcp => "Tcp",
            Self::Dns => "Dns",
            Self::Http => "Http",
            Self::Trace => "Trace",
        }
    }

    fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&k| k == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    fn default_target(self) -> &'static str {
        match self {
            Self::Ping | Self::Trace => "1.1.1.1",
            Self::Tcp => "1.1.1.1:443",
            Self::Dns => "example.com",
            Self::Http => "https://example.com",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiagPreset {
    Quick,
    #[default]
    Standard,
    Thorough,
    SingleFast,
}

impl DiagPreset {
    const ALL: [Self; 4] = [Self::Quick, Self::Standard, Self::Thorough, Self::SingleFast];

    fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&p| p == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    fn params(self, probe: DiagProbeKind) -> (u32, u64, u64, u8, u8) {
        let (count, interval_ms, raw_timeout_ms, hops, per_hop) = match self {
            Self::Quick => (3, 250, 2000, 15, 1),
            Self::Standard => (5, 500, 3000, 20, 2),
            Self::Thorough => (10, 500, 5000, 30, 3),
            Self::SingleFast => (1, 0, 1000, 15, 1),
        };
        let timeout_ms = if probe == DiagProbeKind::Trace {
            raw_timeout_ms.min(1000)
        } else {
            raw_timeout_ms
        };
        (count, interval_ms, timeout_ms, hops, per_hop)
    }

    fn label(self, probe: DiagProbeKind) -> &'static str {
        match (self, probe == DiagProbeKind::Trace) {
            (Self::Quick, true) => "15h·1p·1s",
            (Self::Standard, true) => "20h·2p·1s",
            (Self::Thorough, true) => "30h·3p·1s",
            (Self::SingleFast, true) => "15h·1p·1s",
            (Self::Quick, false) => "3x·2s",
            (Self::Standard, false) => "5x·3s",
            (Self::Thorough, false) => "10x·5s",
            (Self::SingleFast, false) => "1x·1s",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiagFamily {
    #[default]
    Auto,
    Ipv4,
    Ipv6,
}

impl DiagFamily {
    fn next(self) -> Self {
        match self {
            Self::Auto => Self::Ipv4,
            Self::Ipv4 => Self::Ipv6,
            Self::Ipv6 => Self::Auto,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Ipv4 => "IPv4",
            Self::Ipv6 => "IPv6",
        }
    }

    fn to_model(self) -> Option<AddressFamily> {
        match self {
            Self::Auto => None,
            Self::Ipv4 => Some(AddressFamily::Ipv4),
            Self::Ipv6 => Some(AddressFamily::Ipv6),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleFormStep {
    Kind,
    Value,
    Action,
}

#[derive(Clone)]
pub struct RuleForm {
    pub edit_index: Option<usize>,
    pub step: RuleFormStep,
    pub kind_idx: usize,
    pub custom_kind: Option<String>,
    pub value: TextInput,
    pub action: TextInput,
    pub error: Option<String>,
}

struct RuleKindMeta {
    kind: &'static str,
    example: &'static str,
    hint_zh: &'static str,
    hint_en: &'static str,
}

const RULE_KINDS: &[RuleKindMeta] = &[
    RuleKindMeta {
        kind: "domain_suffix",
        example: "google.com",
        hint_zh: "域名后缀",
        hint_en: "Domain suffix",
    },
    RuleKindMeta {
        kind: "domain_exact",
        example: "api.example.com",
        hint_zh: "精确域名",
        hint_en: "Exact domain",
    },
    RuleKindMeta {
        kind: "domain_keyword",
        example: "github",
        hint_zh: "域名关键词",
        hint_en: "Domain keyword",
    },
    RuleKindMeta {
        kind: "ip_cidr",
        example: "192.168.0.0/16",
        hint_zh: "IP/CIDR 网段",
        hint_en: "IP CIDR",
    },
    RuleKindMeta {
        kind: "geoip",
        example: "CN",
        hint_zh: "GeoIP 地区码",
        hint_en: "GeoIP code",
    },
    RuleKindMeta {
        kind: "geosite",
        example: "cn",
        hint_zh: "Geosite 分类",
        hint_en: "Geosite group",
    },
    RuleKindMeta {
        kind: "rule_set",
        example: "ads",
        hint_zh: "引用 [rule_sets]",
        hint_en: "Named rule_set",
    },
    RuleKindMeta {
        kind: "port",
        example: "443",
        hint_zh: "目标端口 (1-65535)",
        hint_en: "Dest port",
    },
    RuleKindMeta {
        kind: "network",
        example: "tcp",
        hint_zh: "协议 (tcp/udp)",
        hint_en: "Network (tcp/udp)",
    },
    RuleKindMeta {
        kind: "process_name",
        example: "curl.exe",
        hint_zh: "进程文件名",
        hint_en: "Process name",
    },
    RuleKindMeta {
        kind: "process_path",
        example: "/usr/bin/curl",
        hint_zh: "进程绝对路径",
        hint_en: "Absolute path",
    },
];

const SIM_INBOUNDS: [Inbound; 4] = [
    Inbound::Socks5,
    Inbound::HttpConnect,
    Inbound::Tun,
    Inbound::Mixed,
];

const DNS_RECORDS: [&str; 5] = ["A", "AAAA", "MX", "TXT", "CNAME"];
const DNS_SERVERS: [&str; 4] = ["1.1.1.1", "8.8.8.8", "223.5.5.5", "tls://1.1.1.1"];

#[derive(Clone)]
struct SimTargetInput(TextInput);

impl Default for SimTargetInput {
    fn default() -> Self {
        Self(TextInput::new("example.com:443".into()))
    }
}

#[derive(Clone)]
struct DiagTargetInput(TextInput);

impl Default for DiagTargetInput {
    fn default() -> Self {
        Self(TextInput::new("1.1.1.1".into()))
    }
}

#[derive(Clone, Debug)]
struct SimNetwork(Network);

impl Default for SimNetwork {
    fn default() -> Self {
        Self(Network::Tcp)
    }
}

#[derive(Clone, Debug)]
struct SimInbound(Inbound);

impl Default for SimInbound {
    fn default() -> Self {
        Self(Inbound::Socks5)
    }
}

#[derive(Clone, Debug)]
struct DiagEgress(Egress);

impl Default for DiagEgress {
    fn default() -> Self {
        Self(Egress::System)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ParsedRule {
    kind: String,
    value: String,
    action: String,
}

#[derive(Debug)]
struct RoutingEditorCache {
    synced_seq: u64,
    synced_identity: Option<(String, String)>,
    doc: Option<DocumentMut>,
    rules: Vec<ParsedRule>,
    direct_local: bool,
    default_action: String,
    rule_sets: Vec<String>,
    dirty: bool,
    parse_error: Option<String>,
}

impl Default for RoutingEditorCache {
    fn default() -> Self {
        Self {
            synced_seq: 0,
            synced_identity: None,
            doc: None,
            rules: Vec::new(),
            direct_local: true,
            default_action: String::new(),
            rule_sets: Vec::new(),
            dirty: false,
            parse_error: None,
        }
    }
}

#[derive(Default, Debug)]
struct DiagStreamCache {
    operation_id: Option<String>,
    last_had_report: bool,
    items: Vec<NetworkResult>,
    seen_ids: HashSet<String>,
}

struct DiagMaxScroll(AtomicUsize);

impl Default for DiagMaxScroll {
    fn default() -> Self {
        Self(AtomicUsize::new(usize::MAX))
    }
}

#[derive(Default)]
pub struct State {
    pub sub_view: SubView,
    pub rules_focus: RulesFocus,
    pub selected_rule: usize,
    pub rules_scroll: usize,
    rules_scroll_cache: AtomicUsize,
    sim_target: SimTargetInput,
    sim_network: SimNetwork,
    sim_inbound: SimInbound,
    sim_process: TextInput,
    pub filter: TextInput,
    pub filter_focused: bool,
    pub rule_form: Option<RuleForm>,
    pub default_action_input: Option<(TextInput, Option<String>)>,
    editor_cache: Mutex<RoutingEditorCache>,

    pub diag_focus: DiagFocus,
    pub diag_probe: DiagProbeKind,
    diag_target: DiagTargetInput,
    diag_dns_record_idx: usize,
    diag_dns_server_idx: usize,
    diag_http_head: bool,
    diag_egress: DiagEgress,
    pub diag_preset: DiagPreset,
    pub diag_family: DiagFamily,
    pub diag_scroll: usize,
    diag_max_scroll: DiagMaxScroll,
    diag_cache: Mutex<DiagStreamCache>,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("State")
            .field("sub_view", &self.sub_view)
            .field("rules_focus", &self.rules_focus)
            .field("selected_rule", &self.selected_rule)
            .field("filter_focused", &self.filter_focused)
            .field("diag_focus", &self.diag_focus)
            .field("diag_probe", &self.diag_probe)
            .field("diag_preset", &self.diag_preset)
            .field("diag_family", &self.diag_family)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum HitTarget {
    SelectSubView(SubView),
    FocusSimTarget,
    CycleSimNetwork,
    CycleSimInbound,
    FocusSimProcess,
    RunExplainRoute,
    ToggleDirectLocal,
    EditDefaultAction,
    ReloadRouting,
    SaveRouting,
    OpenTextEditor,
    AddRule,
    OpenFilter,
    SelectRuleKind(usize),
    SelectRuleFormStep(RuleFormStep),
    SelectActionPreset(String),
    SelectRuleRow(usize),
    SelectDiagProbe(DiagProbeKind),
    FocusDiagTarget,
    CycleDiagDnsRecord,
    CycleDiagDnsServer,
    ToggleDiagHttpMethod,
    CycleDiagEgress,
    CycleDiagPreset,
    CycleDiagFamily,
    RunOrCancelDiag,
    RefreshDiagMeta,
}

struct Hitbox {
    rect: Rect,
    target: HitTarget,
}

const SHORTCUTS_INPUT_ZH: &[(&str, &str)] = &[
    ("Enter", "确认/执行"),
    ("Tab", "下一项"),
    ("Esc", "退出输入"),
];
const SHORTCUTS_INPUT_EN: &[(&str, &str)] = &[
    ("Enter", "Submit/Run"),
    ("Tab", "Next field"),
    ("Esc", "Exit input"),
];

const SHORTCUTS_RULES_ZH: &[(&str, &str)] = &[
    ("v", "网络诊断"),
    ("x", "模拟分流"),
    ("a/e/d", "增/改/删"),
    ("K/J", "上/下移"),
    ("Space", "直连开关"),
    ("Ctrl+S", "保存"),
    ("E", "源码编辑"),
];
const SHORTCUTS_RULES_EN: &[(&str, &str)] = &[
    ("v", "Diagnostics"),
    ("x", "Test route"),
    ("a/e/d", "Add/Edit/Del"),
    ("K/J", "Move up/dn"),
    ("Space", "Direct local"),
    ("Ctrl+S", "Save"),
    ("E", "Raw TOML"),
];

const SHORTCUTS_DIAG_ZH: &[(&str, &str)] = &[
    ("v", "分流规则"),
    ("p", "探针类型"),
    ("g", "出口"),
    ("w", "预设"),
    ("x", "开始诊断"),
    ("c/Esc", "取消"),
];
const SHORTCUTS_DIAG_EN: &[(&str, &str)] = &[
    ("v", "Rules"),
    ("p", "Probe"),
    ("g", "Egress"),
    ("w", "Preset"),
    ("x", "Run diag"),
    ("c/Esc", "Cancel"),
];

pub fn captures_text_input(app: &AppState) -> bool {
    let st = &app.routing;
    match st.sub_view {
        SubView::Rules => {
            st.filter_focused
                || st.rule_form.is_some()
                || st.default_action_input.is_some()
                || matches!(st.rules_focus, RulesFocus::SimTarget | RulesFocus::SimProcess)
        }
        SubView::Diagnostics => st.diag_focus == DiagFocus::Target,
    }
}

pub fn shortcuts(app: &AppState) -> &'static [(&'static str, &'static str)] {
    let en = app.lang == Lang::En;
    if captures_text_input(app) {
        return if en {
            SHORTCUTS_INPUT_EN
        } else {
            SHORTCUTS_INPUT_ZH
        };
    }
    match app.routing.sub_view {
        SubView::Rules => {
            if en {
                SHORTCUTS_RULES_EN
            } else {
                SHORTCUTS_RULES_ZH
            }
        }
        SubView::Diagnostics => {
            if en {
                SHORTCUTS_DIAG_EN
            } else {
                SHORTCUTS_DIAG_ZH
            }
        }
    }
}

pub fn paste_text(app: &mut AppState, text: &str) {
    if !captures_text_input(app) {
        return;
    }
    match app.routing.sub_view {
        SubView::Rules => {
            if let Some(form) = &mut app.routing.rule_form {
                match form.step {
                    RuleFormStep::Value => {
                        form.value.insert(text);
                        form.error = None;
                    }
                    RuleFormStep::Action => {
                        form.action.insert(text);
                        form.error = None;
                    }
                    RuleFormStep::Kind => {}
                }
                return;
            }
            if let Some((input, err)) = &mut app.routing.default_action_input {
                input.insert(text);
                *err = None;
                return;
            }
            if app.routing.filter_focused {
                app.routing.filter.insert(text);
                app.routing.selected_rule = 0;
                return;
            }
            match app.routing.rules_focus {
                RulesFocus::SimTarget => app.routing.sim_target.0.insert(text),
                RulesFocus::SimProcess => app.routing.sim_process.insert(text),
                _ => {}
            }
        }
        SubView::Diagnostics => {
            if app.routing.diag_focus == DiagFocus::Target {
                app.routing.diag_target.0.insert(text);
            }
        }
    }
}

pub fn render(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    sync_routing_doc(app);
    sync_diag_cache(app);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(area);

    let mut hitboxes = Vec::new();
    render_subview_bar(app, frame, chunks[0], &mut hitboxes);

    match app.routing.sub_view {
        SubView::Rules => render_rules_subview(app, frame, chunks[1], &mut hitboxes),
        SubView::Diagnostics => render_diag_subview(app, frame, chunks[1], &mut hitboxes),
    }
}

pub fn handle_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    sync_routing_doc(app);
    sync_diag_cache(app);

    match app.routing.sub_view {
        SubView::Rules => handle_rules_key(app, key),
        SubView::Diagnostics => handle_diag_key(app, key),
    }
}

pub fn handle_mouse(app: &mut AppState, mouse: MouseEvent, area: Rect) -> bool {
    if area.width == 0 || area.height == 0 {
        return false;
    }
    sync_routing_doc(app);
    sync_diag_cache(app);

    match mouse.kind {
        MouseEventKind::ScrollUp => {
            match app.routing.sub_view {
                SubView::Rules => {
                    app.routing.selected_rule = app.routing.selected_rule.saturating_sub(1);
                }
                SubView::Diagnostics => {
                    app.routing.diag_scroll = app.routing.diag_scroll.saturating_sub(3);
                }
            }
            return true;
        }
        MouseEventKind::ScrollDown => {
            match app.routing.sub_view {
                SubView::Rules => {
                    let vis_len = visible_rules_snapshot(app).len();
                    if vis_len > 0 {
                        app.routing.selected_rule =
                            (app.routing.selected_rule + 1).min(vis_len - 1);
                    }
                }
                SubView::Diagnostics => {
                    let cap = app.routing.diag_max_scroll.0.load(Ordering::Relaxed);
                    app.routing.diag_scroll =
                        app.routing.diag_scroll.saturating_add(3).min(cap);
                }
            }
            return true;
        }
        MouseEventKind::Down(MouseButton::Left) => {}
        _ => return false,
    }

    let hitboxes = compute_hitboxes(app, area);
    for hb in hitboxes {
        if rect_contains(hb.rect, mouse.column, mouse.row) {
            activate_hit_target(app, hb.target);
            return true;
        }
    }
    false
}

fn rect_contains(r: Rect, col: u16, row: u16) -> bool {
    col >= r.x
        && col < r.x.saturating_add(r.width)
        && row >= r.y
        && row < r.y.saturating_add(r.height)
}

fn compute_hitboxes(app: &AppState, area: Rect) -> Vec<Hitbox> {
    let mut hitboxes = Vec::new();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(area);
    let _ = build_subview_line(app, chunks[0], &mut hitboxes);
    match app.routing.sub_view {
        SubView::Rules => build_rules_hitboxes(app, chunks[1], &mut hitboxes),
        SubView::Diagnostics => build_diag_hitboxes(app, chunks[1], &mut hitboxes),
    }
    hitboxes
}

fn activate_hit_target(app: &mut AppState, target: HitTarget) {
    match target {
        HitTarget::SelectSubView(view) => switch_subview(app, view),
        HitTarget::FocusSimTarget => {
            clear_inline_overlays(app);
            app.routing.rules_focus = RulesFocus::SimTarget;
        }
        HitTarget::CycleSimNetwork => {
            clear_inline_overlays(app);
            app.routing.sim_network.0 = match app.routing.sim_network.0 {
                Network::Tcp => Network::Udp,
                Network::Udp => Network::Tcp,
            };
            app.routing.rules_focus = RulesFocus::SimNetwork;
        }
        HitTarget::CycleSimInbound => {
            clear_inline_overlays(app);
            app.routing.sim_inbound.0 = next_inbound(app.routing.sim_inbound.0);
            app.routing.rules_focus = RulesFocus::SimInbound;
        }
        HitTarget::FocusSimProcess => {
            clear_inline_overlays(app);
            app.routing.rules_focus = RulesFocus::SimProcess;
        }
        HitTarget::RunExplainRoute => {
            clear_inline_overlays(app);
            dispatch_explain_route(app);
        }
        HitTarget::ToggleDirectLocal => {
            clear_inline_overlays(app);
            toggle_direct_local(app);
        }
        HitTarget::EditDefaultAction => {
            clear_inline_overlays(app);
            open_default_action_editor(app);
        }
        HitTarget::ReloadRouting => reload_routing_doc(app),
        HitTarget::SaveRouting => save_routing_doc(app),
        HitTarget::OpenTextEditor => open_raw_routing_editor(app),
        HitTarget::AddRule => open_add_rule_form(app),
        HitTarget::OpenFilter => {
            app.routing.rule_form = None;
            app.routing.default_action_input = None;
            app.routing.filter_focused = true;
            app.routing.rules_focus = RulesFocus::RulesTable;
        }
        HitTarget::SelectRuleKind(idx) => {
            if let Some(form) = &mut app.routing.rule_form {
                if idx < RULE_KINDS.len() {
                    form.kind_idx = idx;
                    form.custom_kind = None;
                    form.error = None;
                    form.step = RuleFormStep::Value;
                }
            }
        }
        HitTarget::SelectRuleFormStep(step) => {
            if let Some(form) = &mut app.routing.rule_form {
                form.step = step;
                form.error = None;
            }
        }
        HitTarget::SelectActionPreset(action) => {
            if let Some(form) = &mut app.routing.rule_form {
                form.action = TextInput::new(action);
                form.action.replace = false;
                form.error = None;
            } else if let Some((input, err)) = &mut app.routing.default_action_input {
                *input = TextInput::new(action);
                input.replace = false;
                *err = None;
            }
        }
        HitTarget::SelectRuleRow(vis_idx) => {
            clear_inline_overlays(app);
            app.routing.rules_focus = RulesFocus::RulesTable;
            app.routing.selected_rule = vis_idx;
        }
        HitTarget::SelectDiagProbe(kind) => select_diag_probe(app, kind),
        HitTarget::FocusDiagTarget => {
            app.routing.diag_focus = DiagFocus::Target;
        }
        HitTarget::CycleDiagDnsRecord => {
            app.routing.diag_dns_record_idx =
                (app.routing.diag_dns_record_idx + 1) % DNS_RECORDS.len();
        }
        HitTarget::CycleDiagDnsServer => {
            app.routing.diag_dns_server_idx =
                (app.routing.diag_dns_server_idx + 1) % DNS_SERVERS.len();
        }
        HitTarget::ToggleDiagHttpMethod => {
            app.routing.diag_http_head = !app.routing.diag_http_head;
        }
        HitTarget::CycleDiagEgress => cycle_diag_egress(app),
        HitTarget::CycleDiagPreset => {
            app.routing.diag_preset = app.routing.diag_preset.next();
        }
        HitTarget::CycleDiagFamily => {
            app.routing.diag_family = app.routing.diag_family.next();
        }
        HitTarget::RunOrCancelDiag => {
            if app.active_diag_op.is_some() {
                cancel_active_diag(app);
            } else {
                dispatch_network_diagnostics(app);
            }
        }
        HitTarget::RefreshDiagMeta => refresh_diag_metadata(app),
    }
}

fn clear_inline_overlays(app: &mut AppState) {
    app.routing.filter_focused = false;
    app.routing.rule_form = None;
    app.routing.default_action_input = None;
}

fn switch_subview(app: &mut AppState, view: SubView) {
    app.routing.sub_view = view;
    if view == SubView::Diagnostics {
        if app.network_state.is_none() {
            app.send(UiCommand::QueryNetworkState);
        }
        if app.node_tags.is_empty() && app.active_kind() == Some(CoreKind::Core) {
            if let Some(instance) = app.active_instance_name().map(str::to_owned) {
                app.send(UiCommand::LoadNodeTags { instance });
            }
        }
    }
}

fn refresh_diag_metadata(app: &mut AppState) {
    app.send(UiCommand::QueryNetworkState);
    if app.active_kind() == Some(CoreKind::Core) {
        if let Some(instance) = app.active_instance_name().map(str::to_owned) {
            app.send(UiCommand::LoadNodeTags { instance });
        }
    }
}

fn push_pill(
    text: String,
    style: Style,
    target: Option<HitTarget>,
    x: &mut u16,
    y: u16,
    max_x: u16,
    spans: &mut Vec<Span<'static>>,
    hitboxes: &mut Vec<Hitbox>,
) {
    let avail = max_x.saturating_sub(*x) as usize;
    if avail == 0 {
        return;
    }
    let clipped = truncate_display(&text, avail);
    let w = display_width(&clipped) as u16;
    if w == 0 {
        return;
    }
    if let Some(tg) = target {
        hitboxes.push(Hitbox {
            rect: Rect::new(*x, y, w, 1),
            target: tg,
        });
    }
    *x = x.saturating_add(w);
    spans.push(Span::styled(clipped, style));
}

fn build_subview_line(
    app: &AppState,
    area: Rect,
    hitboxes: &mut Vec<Hitbox>,
) -> Line<'static> {
    let t = &app.theme;
    let l = app.lang;
    let mut spans = Vec::new();
    let mut x = area.x;
    let max_x = area.x.saturating_add(area.width);

    push_pill(
        " ".into(),
        t.bg_style(),
        None,
        &mut x,
        area.y,
        max_x,
        &mut spans,
        hitboxes,
    );

    let rules_active = app.routing.sub_view == SubView::Rules;
    let diag_active = app.routing.sub_view == SubView::Diagnostics;

    let rules_label = format!(
        " {} ",
        tr(l, "分流与模拟 Routing & Rules", "Routing & Rules")
    );
    push_pill(
        rules_label,
        t.pill_style(rules_active),
        Some(HitTarget::SelectSubView(SubView::Rules)),
        &mut x,
        area.y,
        max_x,
        &mut spans,
        hitboxes,
    );

    push_pill(
        " ".into(),
        t.bg_style(),
        None,
        &mut x,
        area.y,
        max_x,
        &mut spans,
        hitboxes,
    );

    let diag_label = format!(" {} ", tr(l, "网络诊断 Diagnostics", "Diagnostics"));
    push_pill(
        diag_label,
        t.pill_style(diag_active),
        Some(HitTarget::SelectSubView(SubView::Diagnostics)),
        &mut x,
        area.y,
        max_x,
        &mut spans,
        hitboxes,
    );

    push_pill(
        tr(l, "  [v 切换]", "  [v switch]").into(),
        t.muted_style(),
        None,
        &mut x,
        area.y,
        max_x,
        &mut spans,
        hitboxes,
    );

    let inst_badge = match (app.active_instance_name(), app.active_kind()) {
        (Some(name), Some(CoreKind::Core)) => format!(
            "{} {name} · Core",
            if app.is_running() { "●" } else { "○" }
        ),
        (Some(name), Some(CoreKind::Server)) => format!(
            "{} {name} · {}",
            if app.is_running() { "●" } else { "○" },
            tr(l, "Server (无路由)", "Server (no routing)")
        ),
        _ => tr(l, "未选择实例", "No instance").into(),
    };
    let right_text = format!(" {inst_badge} ");
    let avail = max_x.saturating_sub(x) as usize;
    if avail >= 6 {
        let fitted = truncate_display(&right_text, avail);
        let rw = display_width(&fitted);
        let pad = avail.saturating_sub(rw);
        if pad > 0 {
            spans.push(Span::styled(" ".repeat(pad), t.bg_style()));
        }
        spans.push(Span::styled(fitted, t.muted_style()));
    }

    Line::from(spans)
}

fn render_subview_bar(
    app: &AppState,
    frame: &mut Frame<'_>,
    area: Rect,
    hitboxes: &mut Vec<Hitbox>,
) {
    let line = build_subview_line(app, area, hitboxes);
    frame.render_widget(Paragraph::new(line).style(app.theme.bg_style()), area);
}

// ============================================================================
// Sub-view A: Routing Rules & Interactive Route Simulator
// ============================================================================

fn simulator_height(area: Rect) -> u16 {
    if area.height < 11 {
        return 0;
    }
    let inner_w = area.width.saturating_sub(2);
    let desired = if inner_w < 96 { 8 } else { 7 };
    desired.min(area.height.saturating_sub(5))
}

fn split_rules_layout(area: Rect) -> (Rect, Rect) {
    let sim_h = simulator_height(area);
    if sim_h < 4 {
        return (Rect::default(), area);
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(sim_h), Constraint::Min(1)])
        .split(area);
    (chunks[0], chunks[1])
}

fn build_rules_hitboxes(app: &AppState, area: Rect, hitboxes: &mut Vec<Hitbox>) {
    let (sim_rect, rules_rect) = split_rules_layout(area);
    if sim_rect.height >= 4 && sim_rect.width >= 6 {
        let sim_inner = Rect::new(
            sim_rect.x.saturating_add(1),
            sim_rect.y.saturating_add(1),
            sim_rect.width.saturating_sub(2),
            sim_rect.height.saturating_sub(2),
        );
        let _ = build_simulator_input_lines(app, sim_inner, hitboxes);
    }
    if rules_rect.height >= 3 && rules_rect.width >= 6 {
        let rules_inner = Rect::new(
            rules_rect.x.saturating_add(1),
            rules_rect.y.saturating_add(1),
            rules_rect.width.saturating_sub(2),
            rules_rect.height.saturating_sub(2),
        );
        build_rules_editor_hitboxes(app, rules_inner, hitboxes);
    }
}

fn render_rules_subview(
    app: &AppState,
    frame: &mut Frame<'_>,
    area: Rect,
    hitboxes: &mut Vec<Hitbox>,
) {
    let (sim_rect, rules_rect) = split_rules_layout(area);
    if sim_rect.height >= 4 {
        render_simulator_card(app, frame, sim_rect, hitboxes);
    }
    render_rules_editor_card(app, frame, rules_rect, hitboxes);
}

fn is_sim_focused(focus: RulesFocus) -> bool {
    matches!(
        focus,
        RulesFocus::SimTarget
            | RulesFocus::SimNetwork
            | RulesFocus::SimInbound
            | RulesFocus::SimProcess
            | RulesFocus::SimRun
    )
}

fn render_simulator_card(
    app: &AppState,
    frame: &mut Frame<'_>,
    area: Rect,
    hitboxes: &mut Vec<Hitbox>,
) {
    let t = &app.theme;
    let l = app.lang;
    let focused = is_sim_focused(app.routing.rules_focus);
    let title = tr(
        l,
        " 路由匹配模拟 Route Simulator (f 聚焦 · x 运行) ",
        " Route Simulator (f focus · x test) ",
    );
    let block = t.panel_block(title, focused);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let input_lines = build_simulator_input_lines(app, inner, hitboxes);
    let input_rows = input_lines.len() as u16;
    let mut lines = input_lines;

    let rem_rows = inner.height.saturating_sub(input_rows);
    if rem_rows >= 1 {
        let sep = "─".repeat(inner.width as usize);
        lines.push(Line::styled(sep, t.border_style(false)));
    }
    if rem_rows >= 2 {
        lines.extend(build_explanation_lines(
            app,
            inner.width as usize,
            rem_rows.saturating_sub(1) as usize,
        ));
    }

    frame.render_widget(Paragraph::new(lines).style(t.surface_style()), inner);
}

fn build_simulator_input_lines(
    app: &AppState,
    inner: Rect,
    hitboxes: &mut Vec<Hitbox>,
) -> Vec<Line<'static>> {
    let t = &app.theme;
    let l = app.lang;
    let st = &app.routing;
    let narrow = inner.width < 96;
    let max_x = inner.x.saturating_add(inner.width);

    let mut row0_spans = Vec::new();
    let mut x0 = inner.x;
    let y0 = inner.y;

    let target_focused = st.rules_focus == RulesFocus::SimTarget;
    let target_box_w = if narrow {
        inner.width.saturating_sub(24).clamp(12, 38) as usize
    } else {
        26usize
    };

    push_pill(
        format!("{} ", tr(l, "目标", "Target")),
        if target_focused {
            t.accent_style()
        } else {
            t.muted_style()
        },
        Some(HitTarget::FocusSimTarget),
        &mut x0,
        y0,
        max_x,
        &mut row0_spans,
        hitboxes,
    );
    push_input_box(
        &st.sim_target.0,
        target_focused,
        target_box_w,
        "host[:port]",
        HitTarget::FocusSimTarget,
        t,
        &mut x0,
        y0,
        max_x,
        &mut row0_spans,
        hitboxes,
    );

    let net_focused = st.rules_focus == RulesFocus::SimNetwork;
    let inb_focused = st.rules_focus == RulesFocus::SimInbound;
    let proc_focused = st.rules_focus == RulesFocus::SimProcess;
    let run_focused = st.rules_focus == RulesFocus::SimRun;

    let net_label = format!(
        " {} ",
        match st.sim_network.0 {
            Network::Tcp => "TCP",
            Network::Udp => "UDP",
        }
    );
    let inb_label = format!(" {} ", inbound_label(st.sim_inbound.0));
    let run_label = format!(" ▶ {} ", tr(l, "测试(x)", "Test(x)"));

    if narrow {
        push_pill(
            "  ".into(),
            t.surface_style(),
            None,
            &mut x0,
            y0,
            max_x,
            &mut row0_spans,
            hitboxes,
        );
        push_pill(
            run_label,
            if run_focused {
                t.pill_style(true)
            } else {
                t.badge_running()
            },
            Some(HitTarget::RunExplainRoute),
            &mut x0,
            y0,
            max_x,
            &mut row0_spans,
            hitboxes,
        );

        let mut row1_spans = Vec::new();
        let mut x1 = inner.x;
        let y1 = inner.y.saturating_add(1);
        if y1 < inner.y.saturating_add(inner.height) {
            push_pill(
                format!("{} ", tr(l, "协议", "Net")),
                t.muted_style(),
                Some(HitTarget::CycleSimNetwork),
                &mut x1,
                y1,
                max_x,
                &mut row1_spans,
                hitboxes,
            );
            push_pill(
                net_label,
                t.pill_style(net_focused),
                Some(HitTarget::CycleSimNetwork),
                &mut x1,
                y1,
                max_x,
                &mut row1_spans,
                hitboxes,
            );
            push_pill(
                format!("  {} ", tr(l, "入站", "In")),
                t.muted_style(),
                Some(HitTarget::CycleSimInbound),
                &mut x1,
                y1,
                max_x,
                &mut row1_spans,
                hitboxes,
            );
            push_pill(
                inb_label,
                t.pill_style(inb_focused),
                Some(HitTarget::CycleSimInbound),
                &mut x1,
                y1,
                max_x,
                &mut row1_spans,
                hitboxes,
            );
            push_pill(
                format!("  {} ", tr(l, "进程", "Proc")),
                if proc_focused {
                    t.accent_style()
                } else {
                    t.muted_style()
                },
                Some(HitTarget::FocusSimProcess),
                &mut x1,
                y1,
                max_x,
                &mut row1_spans,
                hitboxes,
            );
            let proc_w = max_x.saturating_sub(x1).saturating_sub(2).clamp(8, 22) as usize;
            push_input_box(
                &st.sim_process,
                proc_focused,
                proc_w,
                tr(l, "可选", "optional"),
                HitTarget::FocusSimProcess,
                t,
                &mut x1,
                y1,
                max_x,
                &mut row1_spans,
                hitboxes,
            );
        }
        vec![Line::from(row0_spans), Line::from(row1_spans)]
    } else {
        push_pill(
            format!("  {} ", tr(l, "协议", "Net")),
            t.muted_style(),
            Some(HitTarget::CycleSimNetwork),
            &mut x0,
            y0,
            max_x,
            &mut row0_spans,
            hitboxes,
        );
        push_pill(
            net_label,
            t.pill_style(net_focused),
            Some(HitTarget::CycleSimNetwork),
            &mut x0,
            y0,
            max_x,
            &mut row0_spans,
            hitboxes,
        );
        push_pill(
            format!("  {} ", tr(l, "入站", "In")),
            t.muted_style(),
            Some(HitTarget::CycleSimInbound),
            &mut x0,
            y0,
            max_x,
            &mut row0_spans,
            hitboxes,
        );
        push_pill(
            inb_label,
            t.pill_style(inb_focused),
            Some(HitTarget::CycleSimInbound),
            &mut x0,
            y0,
            max_x,
            &mut row0_spans,
            hitboxes,
        );
        push_pill(
            format!("  {} ", tr(l, "进程", "Proc")),
            if proc_focused {
                t.accent_style()
            } else {
                t.muted_style()
            },
            Some(HitTarget::FocusSimProcess),
            &mut x0,
            y0,
            max_x,
            &mut row0_spans,
            hitboxes,
        );
        let run_w = display_width(&run_label) as u16 + 2;
        let avail_proc = max_x
            .saturating_sub(x0)
            .saturating_sub(run_w)
            .saturating_sub(2)
            .clamp(8, 22) as usize;
        push_input_box(
            &st.sim_process,
            proc_focused,
            avail_proc,
            tr(l, "可选", "optional"),
            HitTarget::FocusSimProcess,
            t,
            &mut x0,
            y0,
            max_x,
            &mut row0_spans,
            hitboxes,
        );
        push_pill(
            "  ".into(),
            t.surface_style(),
            None,
            &mut x0,
            y0,
            max_x,
            &mut row0_spans,
            hitboxes,
        );
        push_pill(
            run_label,
            if run_focused {
                t.pill_style(true)
            } else {
                t.badge_running()
            },
            Some(HitTarget::RunExplainRoute),
            &mut x0,
            y0,
            max_x,
            &mut row0_spans,
            hitboxes,
        );
        vec![Line::from(row0_spans)]
    }
}

fn push_input_box(
    input: &TextInput,
    focused: bool,
    box_cols: usize,
    placeholder: &str,
    target: HitTarget,
    theme: &Theme,
    x: &mut u16,
    y: u16,
    max_x: u16,
    spans: &mut Vec<Span<'static>>,
    hitboxes: &mut Vec<Hitbox>,
) {
    let start_x = *x;
    let avail = max_x.saturating_sub(start_x) as usize;
    if avail < 3 {
        return;
    }
    let inner_cols = box_cols.min(avail.saturating_sub(2)).max(1);
    let bracket_style = if focused {
        theme.accent_style()
    } else {
        theme.border_style(false)
    };
    spans.push(Span::styled("[", bracket_style));
    *x = x.saturating_add(1);

    let mut content_spans =
        render_text_input_spans(input, focused, inner_cols, theme, placeholder);
    let used_cols: usize = content_spans
        .iter()
        .map(|s| display_width(s.content.as_ref()))
        .sum();
    if used_cols < inner_cols {
        content_spans.push(Span::styled(
            " ".repeat(inner_cols - used_cols),
            if focused {
                theme.surface_alt_style()
            } else {
                theme.surface_style()
            },
        ));
    }
    spans.extend(content_spans);
    *x = x.saturating_add(inner_cols as u16);

    if *x < max_x {
        spans.push(Span::styled("]", bracket_style));
        *x = x.saturating_add(1);
    }

    let box_w = x.saturating_sub(start_x);
    if box_w > 0 {
        hitboxes.push(Hitbox {
            rect: Rect::new(start_x, y, box_w, 1),
            target,
        });
    }
}

fn render_text_input_spans(
    input: &TextInput,
    focused: bool,
    max_cols: usize,
    theme: &Theme,
    placeholder: &str,
) -> Vec<Span<'static>> {
    if max_cols == 0 {
        return Vec::new();
    }
    let bg = if focused {
        theme.surface_alt_style()
    } else {
        theme.surface_style()
    };
    if !focused {
        if input.text.is_empty() {
            return vec![Span::styled(
                truncate_display(placeholder, max_cols),
                theme.muted_style(),
            )];
        }
        return vec![Span::styled(
            truncate_display(&input.text, max_cols),
            theme.text_style(),
        )];
    }

    let byte = input.byte().min(input.text.len());
    let before_full = &input.text[..byte];
    let after_full = &input.text[byte..];

    let mut after_chars = after_full.chars();
    let cursor_ch = after_chars.next().map_or_else(|| " ".to_owned(), |c| c.to_string());
    let after_rest = after_chars.as_str();

    let cursor_w = display_width(&cursor_ch).max(1);
    let remaining = max_cols.saturating_sub(cursor_w);

    let before_w = display_width(before_full);
    let before_clipped = if before_w > remaining {
        tail_display(before_full, remaining)
    } else {
        before_full.to_owned()
    };
    let used_before = display_width(&before_clipped);
    let after_budget = remaining.saturating_sub(used_before);
    let after_clipped = truncate_display(after_rest, after_budget);

    let text_style = if input.replace && !input.text.is_empty() {
        theme.info_style()
    } else {
        bg
    };

    let mut out = Vec::new();
    if !before_clipped.is_empty() {
        out.push(Span::styled(before_clipped, text_style));
    }
    out.push(Span::styled(cursor_ch, theme.selection_style()));
    if !after_clipped.is_empty() {
        out.push(Span::styled(after_clipped, text_style));
    }
    out
}

fn tail_display(s: &str, max_cols: usize) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    if max_cols == 0 {
        return String::new();
    }
    let mut rev: Vec<&str> = Vec::new();
    let mut used = 0usize;
    for g in s.graphemes(true).rev() {
        let w = display_width(g);
        if used + w > max_cols {
            break;
        }
        used += w;
        rev.push(g);
    }
    rev.into_iter().rev().collect()
}

fn build_explanation_lines(
    app: &AppState,
    width: usize,
    max_rows: usize,
) -> Vec<Line<'static>> {
    let t = &app.theme;
    let l = app.lang;
    let Some(exp) = &app.last_route_explanation else {
        let msg = if !app.is_core_running() {
            tr(
                l,
                "提示: 请先启动 Core 实例，随后按 Enter 或 x 模拟分流匹配。",
                "Tip: Start a Core instance, then press Enter or x to simulate routing.",
            )
        } else {
            tr(
                l,
                "按 Enter 或 x 模拟匹配目标请求，查看规则命中与转发路径。",
                "Press Enter or x to test target routing and inspect matched rule & path.",
            )
        };
        return vec![Line::styled(truncate_display(msg, width), t.muted_style())];
    };

    let mut lines = Vec::new();
    let (verdict_text, verdict_style) = route_action_badge(&exp.action, t);
    let req = &exp.request;
    let proc_note = req
        .process
        .as_ref()
        .map(|p| format!(" · proc:{}", p.name))
        .unwrap_or_default();
    let req_desc = format!(
        "{} · {} · {}:{}{}",
        match req.network {
            Network::Tcp => "TCP",
            Network::Udp => "UDP",
        },
        inbound_label(req.inbound),
        req.target.host,
        req.target.port,
        proc_note
    );

    let row1_prefix = format!(
        " {}  {} ",
        verdict_text,
        tr(l, "默认动作:", "Default:")
    );
    let row1_tail = format!("{}  │  {req_desc}", exp.default_action);
    let avail_tail = width.saturating_sub(display_width(&row1_prefix));

    lines.push(Line::from(vec![
        Span::styled(format!(" {verdict_text} "), verdict_style),
        Span::styled(
            format!("  {} ", tr(l, "默认:", "Default:")),
            t.muted_style(),
        ),
        Span::styled(
            truncate_display(&row1_tail, avail_tail),
            t.text_style(),
        ),
    ]));

    if max_rows >= 2 {
        let cond_str = match &exp.condition {
            Some((k, v)) => format!("{k} = {v}"),
            None => tr(l, "(未命中规则 → 回退默认动作)", "(no rule matched → default)").into(),
        };
        let path_str = if exp.path.trim().is_empty() {
            "-".to_owned()
        } else {
            exp.path.clone()
        };
        let detail = format!(
            "{} {cond_str}   {} {path_str}",
            tr(l, "命中条件:", "Condition:"),
            tr(l, "路径:", "Path:")
        );
        lines.push(Line::styled(
            truncate_display(&detail, width),
            t.info_style(),
        ));
    }

    lines
}

fn route_action_badge(action: &RouteAction, t: &Theme) -> (String, Style) {
    match action {
        RouteAction::Direct => ("DIRECT".into(), t.badge_running()),
        RouteAction::Block => (
            "BLOCK".into(),
            if t.is_mono() {
                t.danger_style()
            } else {
                Style::default()
                    .fg(t.bg)
                    .bg(t.danger)
                    .add_modifier(Modifier::BOLD)
            },
        ),
        RouteAction::Proxy(tag) => (format!("PROXY:{tag}"), t.pill_style(true)),
    }
}

fn build_rules_editor_hitboxes(
    app: &AppState,
    inner: Rect,
    hitboxes: &mut Vec<Hitbox>,
) {
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let _ = build_rules_header_line(app, inner, hitboxes);

    let mut row_cursor = inner.y.saturating_add(1);
    let max_y = inner.y.saturating_add(inner.height);
    if row_cursor >= max_y {
        return;
    }

    let overlay_rows = inline_overlay_rows(app, inner.width);
    if overlay_rows > 0 {
        let overlay_rect = Rect::new(
            inner.x,
            row_cursor,
            inner.width,
            overlay_rows.min(max_y.saturating_sub(row_cursor)),
        );
        let _ = build_inline_overlay_lines(app, overlay_rect, hitboxes);
        row_cursor = row_cursor.saturating_add(overlay_rect.height);
    }

    if row_cursor >= max_y {
        return;
    }
    // Table column header
    row_cursor = row_cursor.saturating_add(1);
    if row_cursor >= max_y {
        return;
    }

    let visible = visible_rules_snapshot(app);
    let body_h = max_y.saturating_sub(row_cursor) as usize;
    let sel = app.routing.selected_rule.min(visible.len().saturating_sub(1));
    let prev_scroll = app.routing.rules_scroll_cache.load(Ordering::Relaxed);
    let start = compute_scroll(sel, prev_scroll, body_h);
    for (vis_idx, _) in visible.iter().enumerate().skip(start).take(body_h) {
        let y = row_cursor.saturating_add((vis_idx - start) as u16);
        if y < max_y {
            hitboxes.push(Hitbox {
                rect: Rect::new(inner.x, y, inner.width, 1),
                target: HitTarget::SelectRuleRow(vis_idx),
            });
        }
    }
}

fn render_rules_editor_card(
    app: &AppState,
    frame: &mut Frame<'_>,
    area: Rect,
    hitboxes: &mut Vec<Hitbox>,
) {
    let t = &app.theme;
    let l = app.lang;

    let (dirty, total_count, parse_err) = {
        let cache = app.routing.editor_cache.lock().unwrap_or_else(|e| e.into_inner());
        (cache.dirty, cache.rules.len(), cache.parse_error.clone())
    };
    let visible = visible_rules_snapshot(app);
    let count_badge = if !app.routing.filter.text.trim().is_empty() {
        format!("{}/{}", visible.len(), total_count)
    } else {
        format!("{total_count}")
    };
    let dirty_badge = if dirty {
        tr(l, " · ● 已修改", " · ● Modified")
    } else {
        ""
    };
    let title = format!(
        " {} ({count_badge}){dirty_badge} ",
        tr(l, "分流规则 .routing.toml", "Routing Rules .routing.toml")
    );
    let focused = !is_sim_focused(app.routing.rules_focus);
    let block = t.panel_block(title, focused);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let header_line = build_rules_header_line(app, inner, hitboxes);
    let r_header = Rect::new(inner.x, inner.y, inner.width, 1);
    frame.render_widget(Paragraph::new(header_line).style(t.surface_style()), r_header);

    let mut y = inner.y.saturating_add(1);
    let max_y = inner.y.saturating_add(inner.height);
    if y >= max_y {
        return;
    }

    let overlay_rows = inline_overlay_rows(app, inner.width);
    if overlay_rows > 0 {
        let h = overlay_rows.min(max_y.saturating_sub(y));
        let overlay_rect = Rect::new(inner.x, y, inner.width, h);
        let overlay_lines = build_inline_overlay_lines(app, overlay_rect, hitboxes);
        frame.render_widget(
            Paragraph::new(overlay_lines).style(t.surface_alt_style()),
            overlay_rect,
        );
        y = y.saturating_add(h);
    }

    if y >= max_y {
        return;
    }

    if parse_err.is_some() && !has_parsed_doc(app) {
        let help = Paragraph::new(vec![
            Line::styled(
                tr(
                    l,
                    "无法编辑结构化规则。按 E 打开源码编辑器修复 TOML，或按 r 重新加载。",
                    "Cannot edit structured rules. Press E to fix TOML in editor, or r to reload.",
                ),
                t.muted_style(),
            ),
        ]);
        let rest = Rect::new(inner.x, y, inner.width, max_y.saturating_sub(y));
        frame.render_widget(help, rest);
        return;
    }

    if app.routing_doc.is_none() && app.routing_doc_error.is_none() {
        let msg = if app.active_kind() == Some(CoreKind::Server) {
            tr(
                l,
                "Server 实例不使用 .routing.toml 分流规则。",
                "Server instances do not use .routing.toml routing rules.",
            )
        } else {
            tr(
                l,
                "正在等待加载 .routing.toml（按 r 手动加载）...",
                "Waiting for .routing.toml (press r to load)...",
            )
        };
        let rest = Rect::new(inner.x, y, inner.width, max_y.saturating_sub(y));
        frame.render_widget(Paragraph::new(Line::styled(msg, t.muted_style())), rest);
        return;
    }

    let col_widths = rules_column_widths(inner.width);
    let col_hdr = format!(
        " {} {} {} {}",
        pad_display("#", col_widths.0),
        pad_display(tr(l, "类型 Kind", "Kind"), col_widths.1),
        pad_display(tr(l, "匹配值 Value", "Value"), col_widths.2),
        pad_display(tr(l, "动作 Action", "Action"), col_widths.3),
    );
    frame.render_widget(
        Paragraph::new(Line::styled(col_hdr, t.muted_style())),
        Rect::new(inner.x, y, inner.width, 1),
    );
    y = y.saturating_add(1);
    if y >= max_y {
        return;
    }

    let body_rect = Rect::new(inner.x, y, inner.width, max_y.saturating_sub(y));
    let body_h = body_rect.height as usize;
    if visible.is_empty() {
        let empty_msg = if !app.routing.filter.text.trim().is_empty() {
            tr(l, "  无匹配过滤条件的规则 (Esc 清除过滤)", "  No rules match filter (Esc to clear)")
        } else {
            tr(l, "  暂无分流规则，按 a 添加新规则", "  No routing rules yet — press a to add one")
        };
        frame.render_widget(Paragraph::new(Line::styled(empty_msg, t.muted_style())), body_rect);
        return;
    }

    let sel = app.routing.selected_rule.min(visible.len().saturating_sub(1));
    let prev_scroll = app.routing.rules_scroll_cache.load(Ordering::Relaxed);
    let start = compute_scroll(sel, prev_scroll, body_h);
    app.routing.rules_scroll_cache.store(start, Ordering::Relaxed);
    let mut items = Vec::with_capacity(body_h);
    for (vis_idx, (real_idx, rule)) in visible.iter().enumerate().skip(start).take(body_h) {
        let selected = vis_idx == sel;
        let row_y = body_rect.y.saturating_add((vis_idx - start) as u16);
        hitboxes.push(Hitbox {
            rect: Rect::new(body_rect.x, row_y, body_rect.width, 1),
            target: HitTarget::SelectRuleRow(vis_idx),
        });

        let prefix = if selected { "▸" } else { " " };
        let num = pad_display(&(real_idx + 1).to_string(), col_widths.0);
        let kind = pad_display(&rule.kind, col_widths.1);
        let val = pad_display(&rule.value, col_widths.2);
        let act = pad_display(&rule.action, col_widths.3);

        let base_style = if selected {
            t.selection_style()
        } else {
            t.text_style()
        };
        let act_style = if selected {
            t.selection_style()
        } else {
            action_text_style(&rule.action, t)
        };
        let kind_style = if selected {
            t.selection_style()
        } else {
            t.info_style()
        };
        let num_style = if selected {
            t.selection_style()
        } else {
            t.muted_style()
        };

        items.push(ListItem::new(Line::from(vec![
            Span::styled(prefix, base_style),
            Span::styled(num, num_style),
            Span::styled(" ", base_style),
            Span::styled(kind, kind_style),
            Span::styled(" ", base_style),
            Span::styled(val, base_style),
            Span::styled(" ", base_style),
            Span::styled(act, act_style),
        ])));
    }
    frame.render_widget(List::new(items), body_rect);
}

fn rules_column_widths(total: u16) -> (usize, usize, usize, usize) {
    let w = total as usize;
    let num_w = 3usize;
    let kind_w = if w >= 100 { 16 } else { 14 };
    let act_w = if w >= 100 { 18 } else { 14 };
    let fixed = 1 + num_w + 1 + kind_w + 1 + 1 + act_w;
    let val_w = w.saturating_sub(fixed).max(8);
    (num_w, kind_w, val_w, act_w)
}

fn action_text_style(action: &str, t: &Theme) -> Style {
    match action {
        "direct" => t.success_style(),
        "block" => t.danger_style(),
        s if s.starts_with("proxy:") => t.accent_style(),
        _ => t.warning_style(),
    }
}

fn build_rules_header_line(
    app: &AppState,
    inner: Rect,
    hitboxes: &mut Vec<Hitbox>,
) -> Line<'static> {
    let t = &app.theme;
    let l = app.lang;
    let (direct_local, default_action, dirty) = {
        let cache = app.routing.editor_cache.lock().unwrap_or_else(|e| e.into_inner());
        (
            cache.direct_local,
            cache.default_action.clone(),
            cache.dirty,
        )
    };

    let mut spans = Vec::new();
    let mut x = inner.x;
    let y = inner.y;
    let max_x = inner.x.saturating_add(inner.width);

    let dl_label = format!(
        " direct_local:{} ",
        if direct_local { "ON" } else { "OFF" }
    );
    let dl_style = if app.routing.rules_focus == RulesFocus::DirectLocal {
        t.pill_style(true)
    } else if direct_local {
        t.badge_running()
    } else {
        t.badge_stopped()
    };
    push_pill(
        dl_label,
        dl_style,
        Some(HitTarget::ToggleDirectLocal),
        &mut x,
        y,
        max_x,
        &mut spans,
        hitboxes,
    );
    push_pill(
        " ".into(),
        t.surface_style(),
        None,
        &mut x,
        y,
        max_x,
        &mut spans,
        hitboxes,
    );

    let def_shown = if default_action.is_empty() {
        "-".to_owned()
    } else {
        truncate_display(&default_action, 18)
    };
    let def_label = format!(" default:{def_shown} ");
    let def_style = if app.routing.rules_focus == RulesFocus::DefaultAction {
        t.pill_style(true)
    } else {
        t.surface_alt_style()
    };
    push_pill(
        def_label,
        def_style,
        Some(HitTarget::EditDefaultAction),
        &mut x,
        y,
        max_x,
        &mut spans,
        hitboxes,
    );

    push_pill(
        " ".into(),
        t.surface_style(),
        None,
        &mut x,
        y,
        max_x,
        &mut spans,
        hitboxes,
    );

    // Compact action pills
    push_pill(
        format!(" +{} ", tr(l, "添加(a)", "Add(a)")),
        t.surface_alt_style(),
        Some(HitTarget::AddRule),
        &mut x,
        y,
        max_x,
        &mut spans,
        hitboxes,
    );
    push_pill(
        " ".into(),
        t.surface_style(),
        None,
        &mut x,
        y,
        max_x,
        &mut spans,
        hitboxes,
    );
    push_pill(
        " / ".into(),
        t.surface_alt_style(),
        Some(HitTarget::OpenFilter),
        &mut x,
        y,
        max_x,
        &mut spans,
        hitboxes,
    );
    push_pill(
        " ".into(),
        t.surface_style(),
        None,
        &mut x,
        y,
        max_x,
        &mut spans,
        hitboxes,
    );
    push_pill(
        format!(" {} ", tr(l, "重载(r)", "Reload(r)")),
        t.surface_alt_style(),
        Some(HitTarget::ReloadRouting),
        &mut x,
        y,
        max_x,
        &mut spans,
        hitboxes,
    );
    push_pill(
        " ".into(),
        t.surface_style(),
        None,
        &mut x,
        y,
        max_x,
        &mut spans,
        hitboxes,
    );
    push_pill(
        format!(" {} ", tr(l, "保存(^S)", "Save(^S)")),
        if dirty {
            t.pill_style(true)
        } else {
            t.surface_alt_style()
        },
        Some(HitTarget::SaveRouting),
        &mut x,
        y,
        max_x,
        &mut spans,
        hitboxes,
    );
    push_pill(
        " ".into(),
        t.surface_style(),
        None,
        &mut x,
        y,
        max_x,
        &mut spans,
        hitboxes,
    );
    push_pill(
        format!(" {} ", tr(l, "源码(E)", "TOML(E)")),
        t.surface_alt_style(),
        Some(HitTarget::OpenTextEditor),
        &mut x,
        y,
        max_x,
        &mut spans,
        hitboxes,
    );

    if let Some(doc) = &app.routing_doc {
        let avail = max_x.saturating_sub(x) as usize;
        if avail >= 8 {
            let path_s = format!("  {}", doc.path.display());
            let clipped = if display_width(&path_s) > avail {
                format!(" …{}", tail_display(&doc.path.display().to_string(), avail.saturating_sub(2)))
            } else {
                path_s
            };
            let pad = avail.saturating_sub(display_width(&clipped));
            if pad > 0 {
                spans.push(Span::styled(" ".repeat(pad), t.surface_style()));
            }
            spans.push(Span::styled(clipped, t.muted_style()));
        }
    }

    Line::from(spans)
}

fn inline_overlay_rows(app: &AppState, width: u16) -> u16 {
    let has_parse_err = {
        let cache = app.routing.editor_cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.parse_error.is_some()
    };
    if has_parse_err {
        return 1;
    }
    if app.routing.default_action_input.is_some() {
        return if width < 90 { 2 } else { 1 };
    }
    if app.routing.rule_form.is_some() {
        return 2;
    }
    if app.routing.filter_focused || !app.routing.filter.text.is_empty() {
        return 1;
    }
    0
}

fn build_inline_overlay_lines(
    app: &AppState,
    rect: Rect,
    hitboxes: &mut Vec<Hitbox>,
) -> Vec<Line<'static>> {
    let t = &app.theme;
    let l = app.lang;
    let parse_err = {
        let cache = app.routing.editor_cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.parse_error.clone()
    };
    if let Some(err) = parse_err {
        let msg = format!(
            " ! {}: {err}",
            tr(l, "TOML 解析错误", "TOML parse error")
        );
        return vec![Line::styled(
            truncate_display(&msg, rect.width as usize),
            t.danger_style(),
        )];
    }

    if let Some((input, err)) = &app.routing.default_action_input {
        let max_x = rect.x.saturating_add(rect.width);
        let mut x = rect.x;
        let y = rect.y;
        let mut spans = Vec::new();
        push_pill(
            format!(" {} ", tr(l, "默认动作 default_action:", "default_action:")),
            t.accent_style(),
            None,
            &mut x,
            y,
            max_x,
            &mut spans,
            hitboxes,
        );
        let box_w = rect.width.saturating_sub(26).clamp(12, 28) as usize;
        push_input_box(
            input,
            true,
            box_w,
            "direct | block | proxy:TAG",
            HitTarget::EditDefaultAction,
            t,
            &mut x,
            y,
            max_x,
            &mut spans,
            hitboxes,
        );
        for preset in action_presets(app).into_iter().take(4) {
            push_pill(
                " ".into(),
                t.surface_alt_style(),
                None,
                &mut x,
                y,
                max_x,
                &mut spans,
                hitboxes,
            );
            push_pill(
                format!(" {preset} "),
                t.pill_style(input.text.trim() == preset),
                Some(HitTarget::SelectActionPreset(preset)),
                &mut x,
                y,
                max_x,
                &mut spans,
                hitboxes,
            );
        }
        let mut lines = vec![Line::from(spans)];
        if rect.height >= 2 {
            let line2 = if let Some(e) = err {
                Line::styled(truncate_display(&format!(" ! {e}"), rect.width as usize), t.danger_style())
            } else {
                Line::styled(
                    truncate_display(
                        tr(l, " Enter 应用 · ↑/↓ 选择预设 · Esc 取消", " Enter apply · ↑/↓ presets · Esc cancel"),
                        rect.width as usize,
                    ),
                    t.muted_style(),
                )
            };
            lines.push(line2);
        }
        return lines;
    }

    if let Some(form) = &app.routing.rule_form {
        return build_rule_form_lines(app, form, rect, hitboxes);
    }

    // Filter bar
    let mut x = rect.x;
    let max_x = rect.x.saturating_add(rect.width);
    let mut spans = Vec::new();
    push_pill(
        format!(" / {} ", tr(l, "过滤:", "Filter:")),
        if app.routing.filter_focused {
            t.accent_style()
        } else {
            t.muted_style()
        },
        Some(HitTarget::OpenFilter),
        &mut x,
        rect.y,
        max_x,
        &mut spans,
        hitboxes,
    );
    let box_w = rect.width.saturating_sub(24).clamp(10, 40) as usize;
    push_input_box(
        &app.routing.filter,
        app.routing.filter_focused,
        box_w,
        tr(l, "输入关键词...", "keyword..."),
        HitTarget::OpenFilter,
        t,
        &mut x,
        rect.y,
        max_x,
        &mut spans,
        hitboxes,
    );
    push_pill(
        tr(l, "  (Enter 锁定 · Esc 清除)", "  (Enter lock · Esc clear)").into(),
        t.muted_style(),
        None,
        &mut x,
        rect.y,
        max_x,
        &mut spans,
        hitboxes,
    );
    vec![Line::from(spans)]
}

fn build_rule_form_lines(
    app: &AppState,
    form: &RuleForm,
    rect: Rect,
    hitboxes: &mut Vec<Hitbox>,
) -> Vec<Line<'static>> {
    let t = &app.theme;
    let l = app.lang;
    let max_x = rect.x.saturating_add(rect.width);
    let mode_tag = if form.edit_index.is_some() {
        tr(l, "编辑规则", "Edit Rule")
    } else {
        tr(l, "新增规则", "Add Rule")
    };

    let mut row0 = Vec::new();
    let mut x0 = rect.x;
    let y0 = rect.y;
    push_pill(
        format!(" {mode_tag} "),
        t.accent_style(),
        None,
        &mut x0,
        y0,
        max_x,
        &mut row0,
        hitboxes,
    );

    let step_pills = [
        (RuleFormStep::Kind, tr(l, "1.类型", "1.Kind")),
        (RuleFormStep::Value, tr(l, "2.匹配值", "2.Value")),
        (RuleFormStep::Action, tr(l, "3.动作", "3.Action")),
    ];
    for (step, lbl) in step_pills {
        push_pill(
            format!(" {lbl} "),
            t.pill_style(form.step == step),
            Some(HitTarget::SelectRuleFormStep(step)),
            &mut x0,
            y0,
            max_x,
            &mut row0,
            hitboxes,
        );
        push_pill(
            " ".into(),
            t.surface_alt_style(),
            None,
            &mut x0,
            y0,
            max_x,
            &mut row0,
            hitboxes,
        );
    }

    let selected_kind = form_kind_str(form);
    match form.step {
        RuleFormStep::Kind => {
            let meta = RULE_KINDS.get(form.kind_idx).unwrap_or(&RULE_KINDS[0]);
            let desc = format!(
                "▸ {selected_kind} ({}, e.g. {})",
                if l == Lang::En { meta.hint_en } else { meta.hint_zh },
                meta.example
            );
            push_pill(
                desc,
                t.text_style(),
                None,
                &mut x0,
                y0,
                max_x,
                &mut row0,
                hitboxes,
            );
        }
        RuleFormStep::Value => {
            push_pill(
                format!("{selected_kind} = "),
                t.info_style(),
                None,
                &mut x0,
                y0,
                max_x,
                &mut row0,
                hitboxes,
            );
            let meta = RULE_KINDS.get(form.kind_idx).unwrap_or(&RULE_KINDS[0]);
            let box_w = max_x.saturating_sub(x0).saturating_sub(2).clamp(12, 34) as usize;
            push_input_box(
                &form.value,
                true,
                box_w,
                meta.example,
                HitTarget::SelectRuleFormStep(RuleFormStep::Value),
                t,
                &mut x0,
                y0,
                max_x,
                &mut row0,
                hitboxes,
            );
        }
        RuleFormStep::Action => {
            push_pill(
                format!("{} → ", truncate_display(&form.value.text, 16)),
                t.muted_style(),
                None,
                &mut x0,
                y0,
                max_x,
                &mut row0,
                hitboxes,
            );
            let box_w = max_x.saturating_sub(x0).saturating_sub(2).clamp(12, 26) as usize;
            push_input_box(
                &form.action,
                true,
                box_w,
                "direct | block | proxy:TAG",
                HitTarget::SelectRuleFormStep(RuleFormStep::Action),
                t,
                &mut x0,
                y0,
                max_x,
                &mut row0,
                hitboxes,
            );
        }
    }

    let mut lines = vec![Line::from(row0)];
    if rect.height < 2 {
        return lines;
    }

    let y1 = rect.y.saturating_add(1);
    let mut row1 = Vec::new();
    let mut x1 = rect.x;
    if let Some(err) = &form.error {
        push_pill(
            format!(" ! {err}"),
            t.danger_style(),
            None,
            &mut x1,
            y1,
            max_x,
            &mut row1,
            hitboxes,
        );
    } else {
        match form.step {
            RuleFormStep::Kind => {
                // Show sliding window of clickable kind pills around kind_idx
                let start_idx = form.kind_idx.saturating_sub(2);
                let indices: Vec<usize> = (start_idx..RULE_KINDS.len())
                    .chain(0..start_idx)
                    .collect();
                push_pill(
                    " ".into(),
                    t.surface_alt_style(),
                    None,
                    &mut x1,
                    y1,
                    max_x,
                    &mut row1,
                    hitboxes,
                );
                for idx in indices {
                    let active = idx == form.kind_idx && form.custom_kind.is_none();
                    let label = format!(" {} ", RULE_KINDS[idx].kind);
                    if x1.saturating_add(display_width(&label) as u16) > max_x {
                        break;
                    }
                    push_pill(
                        label,
                        t.pill_style(active),
                        Some(HitTarget::SelectRuleKind(idx)),
                        &mut x1,
                        y1,
                        max_x,
                        &mut row1,
                        hitboxes,
                    );
                    push_pill(
                        " ".into(),
                        t.surface_alt_style(),
                        None,
                        &mut x1,
                        y1,
                        max_x,
                        &mut row1,
                        hitboxes,
                    );
                }
            }
            RuleFormStep::Value => {
                let rule_sets_hint = {
                    let cache = app.routing.editor_cache.lock().unwrap_or_else(|e| e.into_inner());
                    if selected_kind == "rule_set" && !cache.rule_sets.is_empty() {
                        format!(
                            " {}: {} · ",
                            tr(l, "可用 rule_sets", "rule_sets"),
                            cache.rule_sets.join(", ")
                        )
                    } else {
                        String::new()
                    }
                };
                let hint = format!(
                    " {rule_sets_hint}{}",
                    tr(
                        l,
                        "Enter 下一步 · Shift+Tab 返回类型 · Esc 取消",
                        "Enter next · Shift+Tab back · Esc cancel"
                    )
                );
                push_pill(hint, t.muted_style(), None, &mut x1, y1, max_x, &mut row1, hitboxes);
            }
            RuleFormStep::Action => {
                push_pill(
                    format!(" {} ", tr(l, "预设(↑/↓):", "Presets(↑/↓):")),
                    t.muted_style(),
                    None,
                    &mut x1,
                    y1,
                    max_x,
                    &mut row1,
                    hitboxes,
                );
                for preset in action_presets(app).into_iter().take(5) {
                    let active = form.action.text.trim() == preset;
                    let label = format!(" {preset} ");
                    if x1.saturating_add(display_width(&label) as u16) > max_x {
                        break;
                    }
                    push_pill(
                        label,
                        t.pill_style(active),
                        Some(HitTarget::SelectActionPreset(preset)),
                        &mut x1,
                        y1,
                        max_x,
                        &mut row1,
                        hitboxes,
                    );
                    push_pill(
                        " ".into(),
                        t.surface_alt_style(),
                        None,
                        &mut x1,
                        y1,
                        max_x,
                        &mut row1,
                        hitboxes,
                    );
                }
            }
        }
    }
    lines.push(Line::from(row1));
    lines
}

fn handle_rules_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    if app.routing.rule_form.is_some() {
        return handle_rule_form_key(app, key);
    }
    if app.routing.default_action_input.is_some() {
        return handle_default_action_key(app, key);
    }
    if app.routing.filter_focused {
        return handle_filter_key(app, key);
    }

    match app.routing.rules_focus {
        RulesFocus::SimTarget | RulesFocus::SimProcess => return handle_sim_text_key(app, key),
        RulesFocus::SimNetwork | RulesFocus::SimInbound | RulesFocus::SimRun => {
            if handle_sim_pill_key(app, key) == KeyOutcome::Handled {
                return KeyOutcome::Handled;
            }
        }
        RulesFocus::DirectLocal => match key.code {
            KeyCode::Char(' ') | KeyCode::Enter => {
                toggle_direct_local(app);
                return KeyOutcome::Handled;
            }
            KeyCode::Tab => {
                app.routing.rules_focus = RulesFocus::DefaultAction;
                return KeyOutcome::Handled;
            }
            KeyCode::BackTab => {
                app.routing.rules_focus = RulesFocus::RulesTable;
                return KeyOutcome::Handled;
            }
            KeyCode::Esc => {
                app.routing.rules_focus = RulesFocus::RulesTable;
                return KeyOutcome::Handled;
            }
            _ => {}
        },
        RulesFocus::DefaultAction => match key.code {
            KeyCode::Char(' ') | KeyCode::Enter => {
                open_default_action_editor(app);
                return KeyOutcome::Handled;
            }
            KeyCode::Tab => {
                app.routing.rules_focus = RulesFocus::RulesTable;
                return KeyOutcome::Handled;
            }
            KeyCode::BackTab => {
                app.routing.rules_focus = RulesFocus::DirectLocal;
                return KeyOutcome::Handled;
            }
            KeyCode::Esc => {
                app.routing.rules_focus = RulesFocus::RulesTable;
                return KeyOutcome::Handled;
            }
            _ => {}
        },
        RulesFocus::RulesTable => {}
    }

    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('s') {
        save_routing_doc(app);
        return KeyOutcome::Handled;
    }

    if key.modifiers.contains(KeyModifiers::ALT) {
        match key.code {
            KeyCode::Up => {
                move_selected_rule(app, -1);
                return KeyOutcome::Handled;
            }
            KeyCode::Down => {
                move_selected_rule(app, 1);
                return KeyOutcome::Handled;
            }
            _ => {}
        }
    }

    match key.code {
        KeyCode::Char('v') => {
            switch_subview(app, SubView::Diagnostics);
            KeyOutcome::Handled
        }
        KeyCode::Tab => {
            app.routing.rules_focus = next_rules_focus(app.routing.rules_focus, false);
            KeyOutcome::Handled
        }
        KeyCode::BackTab => {
            app.routing.rules_focus = next_rules_focus(app.routing.rules_focus, true);
            KeyOutcome::Handled
        }
        KeyCode::Char('f') => {
            app.routing.rules_focus = RulesFocus::SimTarget;
            KeyOutcome::Handled
        }
        KeyCode::Char('p') => {
            app.routing.rules_focus = RulesFocus::SimProcess;
            KeyOutcome::Handled
        }
        KeyCode::Char('n') => {
            app.routing.sim_network.0 = match app.routing.sim_network.0 {
                Network::Tcp => Network::Udp,
                Network::Udp => Network::Tcp,
            };
            KeyOutcome::Handled
        }
        KeyCode::Char('i') => {
            app.routing.sim_inbound.0 = next_inbound(app.routing.sim_inbound.0);
            KeyOutcome::Handled
        }
        KeyCode::Char('x') => {
            dispatch_explain_route(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('r') | KeyCode::Char('R') => {
            reload_routing_doc(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('E') => {
            open_raw_routing_editor(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('a') => {
            open_add_rule_form(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('e') | KeyCode::Enter => {
            open_edit_rule_form(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('d') | KeyCode::Delete => {
            delete_selected_rule(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('K') => {
            move_selected_rule(app, -1);
            KeyOutcome::Handled
        }
        KeyCode::Char('J') => {
            move_selected_rule(app, 1);
            KeyOutcome::Handled
        }
        KeyCode::Char(' ') => {
            toggle_direct_local(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('o') => {
            open_default_action_editor(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('/') => {
            app.routing.filter_focused = true;
            KeyOutcome::Handled
        }
        KeyCode::Esc if !app.routing.filter.text.is_empty() => {
            app.routing.filter = TextInput::default();
            app.routing.selected_rule = 0;
            KeyOutcome::Handled
        }
        KeyCode::Up | KeyCode::Char('k') => {
            app.routing.selected_rule = app.routing.selected_rule.saturating_sub(1);
            KeyOutcome::Handled
        }
        KeyCode::Down | KeyCode::Char('j') => {
            let len = visible_rules_snapshot(app).len();
            if len > 0 {
                app.routing.selected_rule = (app.routing.selected_rule + 1).min(len - 1);
            }
            KeyOutcome::Handled
        }
        KeyCode::PageUp => {
            app.routing.selected_rule = app.routing.selected_rule.saturating_sub(10);
            KeyOutcome::Handled
        }
        KeyCode::PageDown => {
            let len = visible_rules_snapshot(app).len();
            if len > 0 {
                app.routing.selected_rule = (app.routing.selected_rule + 10).min(len - 1);
            }
            KeyOutcome::Handled
        }
        KeyCode::Home | KeyCode::Char('g') => {
            app.routing.selected_rule = 0;
            KeyOutcome::Handled
        }
        KeyCode::End | KeyCode::Char('G') => {
            let len = visible_rules_snapshot(app).len();
            app.routing.selected_rule = len.saturating_sub(1);
            KeyOutcome::Handled
        }
        _ => KeyOutcome::Ignored,
    }
}

fn next_rules_focus(cur: RulesFocus, reverse: bool) -> RulesFocus {
    const ORDER: [RulesFocus; 8] = [
        RulesFocus::RulesTable,
        RulesFocus::SimTarget,
        RulesFocus::SimNetwork,
        RulesFocus::SimInbound,
        RulesFocus::SimProcess,
        RulesFocus::SimRun,
        RulesFocus::DirectLocal,
        RulesFocus::DefaultAction,
    ];
    let idx = ORDER.iter().position(|&f| f == cur).unwrap_or(0);
    let next = if reverse {
        (idx + ORDER.len() - 1) % ORDER.len()
    } else {
        (idx + 1) % ORDER.len()
    };
    ORDER[next]
}

fn handle_sim_text_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    match key.code {
        KeyCode::Esc => {
            app.routing.rules_focus = RulesFocus::RulesTable;
            KeyOutcome::Handled
        }
        KeyCode::Tab => {
            app.routing.rules_focus = next_rules_focus(app.routing.rules_focus, false);
            KeyOutcome::Handled
        }
        KeyCode::BackTab => {
            app.routing.rules_focus = next_rules_focus(app.routing.rules_focus, true);
            KeyOutcome::Handled
        }
        KeyCode::Enter => {
            dispatch_explain_route(app);
            KeyOutcome::Handled
        }
        _ => {
            match app.routing.rules_focus {
                RulesFocus::SimTarget => app.routing.sim_target.0.key(key),
                RulesFocus::SimProcess => app.routing.sim_process.key(key),
                _ => {}
            }
            KeyOutcome::Handled
        }
    }
}

fn handle_sim_pill_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    match (app.routing.rules_focus, key.code) {
        (RulesFocus::SimNetwork, KeyCode::Char(' ') | KeyCode::Enter | KeyCode::Left | KeyCode::Right) => {
            app.routing.sim_network.0 = match app.routing.sim_network.0 {
                Network::Tcp => Network::Udp,
                Network::Udp => Network::Tcp,
            };
            KeyOutcome::Handled
        }
        (RulesFocus::SimInbound, KeyCode::Char(' ') | KeyCode::Enter | KeyCode::Right) => {
            app.routing.sim_inbound.0 = next_inbound(app.routing.sim_inbound.0);
            KeyOutcome::Handled
        }
        (RulesFocus::SimInbound, KeyCode::Left) => {
            app.routing.sim_inbound.0 = prev_inbound(app.routing.sim_inbound.0);
            KeyOutcome::Handled
        }
        (RulesFocus::SimRun, KeyCode::Char(' ') | KeyCode::Enter) => {
            dispatch_explain_route(app);
            KeyOutcome::Handled
        }
        (_, KeyCode::Esc) => {
            app.routing.rules_focus = RulesFocus::RulesTable;
            KeyOutcome::Handled
        }
        _ => KeyOutcome::Ignored,
    }
}

fn handle_filter_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    match key.code {
        KeyCode::Esc => {
            app.routing.filter_focused = false;
            app.routing.filter = TextInput::default();
            app.routing.selected_rule = 0;
            KeyOutcome::Handled
        }
        KeyCode::Enter => {
            app.routing.filter_focused = false;
            app.routing.selected_rule = 0;
            KeyOutcome::Handled
        }
        _ => {
            app.routing.filter.key(key);
            app.routing.selected_rule = 0;
            KeyOutcome::Handled
        }
    }
}

fn handle_default_action_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    let presets = action_presets(app);
    let Some((mut input, mut err)) = app.routing.default_action_input.take() else {
        return KeyOutcome::Ignored;
    };
    match key.code {
        KeyCode::Esc => KeyOutcome::Handled,
        KeyCode::Up | KeyCode::Down => {
            if !presets.is_empty() {
                let cur = presets.iter().position(|p| p == input.text.trim());
                let next_idx = match (cur, key.code == KeyCode::Down) {
                    (Some(i), true) => (i + 1) % presets.len(),
                    (Some(i), false) => (i + presets.len() - 1) % presets.len(),
                    (None, _) => 0,
                };
                input = TextInput::new(presets[next_idx].clone());
                input.replace = false;
                err = None;
            }
            app.routing.default_action_input = Some((input, err));
            KeyOutcome::Handled
        }
        KeyCode::Enter => {
            let trimmed = input.text.trim().to_owned();
            match parse_action(&trimmed) {
                Ok(_) => {
                    let res = {
                        let mut cache = app.routing.editor_cache.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(doc) = cache.doc.as_mut() {
                            set_table_string(doc.as_table_mut(), "default_action", &trimmed);
                            refresh_cache_summary(&mut cache);
                            cache.dirty = true;
                            Ok(())
                        } else {
                            Err(tr(
                                app.lang,
                                "未加载有效的 .routing.toml 文档",
                                "No valid .routing.toml loaded",
                            )
                            .to_owned())
                        }
                    };
                    if let Err(msg) = res {
                        app.set_toast(false, msg);
                    }
                    KeyOutcome::Handled
                }
                Err(e) => {
                    app.routing.default_action_input = Some((input, Some(format!("{e}"))));
                    KeyOutcome::Handled
                }
            }
        }
        _ => {
            input.key(key);
            err = None;
            app.routing.default_action_input = Some((input, err));
            KeyOutcome::Handled
        }
    }
}

fn handle_rule_form_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    let presets = action_presets(app);
    let Some(mut form) = app.routing.rule_form.take() else {
        return KeyOutcome::Ignored;
    };

    if key.code == KeyCode::Esc {
        return KeyOutcome::Handled;
    }

    match form.step {
        RuleFormStep::Kind => match key.code {
            KeyCode::Left | KeyCode::Up | KeyCode::Char('h') | KeyCode::Char('k') | KeyCode::BackTab => {
                form.kind_idx = (form.kind_idx + RULE_KINDS.len() - 1) % RULE_KINDS.len();
                form.custom_kind = None;
                form.error = None;
            }
            KeyCode::Right | KeyCode::Down | KeyCode::Char('l') | KeyCode::Char('j') | KeyCode::Tab => {
                form.kind_idx = (form.kind_idx + 1) % RULE_KINDS.len();
                form.custom_kind = None;
                form.error = None;
            }
            KeyCode::Enter => {
                form.step = RuleFormStep::Value;
                form.error = None;
            }
            KeyCode::Char(c) if c.is_ascii_alphabetic() => {
                let low = c.to_ascii_lowercase();
                if let Some(next) = (1..=RULE_KINDS.len())
                    .map(|off| (form.kind_idx + off) % RULE_KINDS.len())
                    .find(|&idx| RULE_KINDS[idx].kind.starts_with(low))
                {
                    form.kind_idx = next;
                    form.custom_kind = None;
                    form.error = None;
                }
            }
            _ => {}
        },
        RuleFormStep::Value => match key.code {
            KeyCode::BackTab => {
                form.step = RuleFormStep::Kind;
                form.error = None;
            }
            KeyCode::Tab | KeyCode::Enter => {
                let kind = form_kind_str(&form).to_owned();
                let val = form.value.text.trim();
                match RuleSpec::validate_value(&kind, val) {
                    Ok(()) => {
                        form.step = RuleFormStep::Action;
                        form.error = None;
                    }
                    Err(e) => {
                        form.error = Some(format!("{e}"));
                    }
                }
            }
            _ => {
                form.value.key(key);
                form.error = None;
            }
        },
        RuleFormStep::Action => match key.code {
            KeyCode::BackTab => {
                form.step = RuleFormStep::Value;
                form.error = None;
            }
            KeyCode::Up | KeyCode::Down => {
                if !presets.is_empty() {
                    let cur = presets.iter().position(|p| p == form.action.text.trim());
                    let next_idx = match (cur, key.code == KeyCode::Down) {
                        (Some(i), true) => (i + 1) % presets.len(),
                        (Some(i), false) => (i + presets.len() - 1) % presets.len(),
                        (None, _) => 0,
                    };
                    form.action = TextInput::new(presets[next_idx].clone());
                    form.action.replace = false;
                    form.error = None;
                }
            }
            KeyCode::Enter => {
                let kind = form_kind_str(&form).to_owned();
                let val = form.value.text.trim().to_owned();
                let act = form.action.text.trim().to_owned();
                if let Err(e) = RuleSpec::validate_value(&kind, &val) {
                    form.error = Some(format!("{e}"));
                    form.step = RuleFormStep::Value;
                    app.routing.rule_form = Some(form);
                    return KeyOutcome::Handled;
                }
                if let Err(e) = parse_action(&act) {
                    form.error = Some(format!("{e}"));
                    app.routing.rule_form = Some(form);
                    return KeyOutcome::Handled;
                }
                let res = commit_rule_form(app, form.edit_index, &kind, &val, &act);
                match res {
                    Ok(new_vis_idx) => {
                        app.routing.selected_rule = new_vis_idx;
                        return KeyOutcome::Handled;
                    }
                    Err(e) => {
                        form.error = Some(e);
                    }
                }
            }
            _ => {
                form.action.key(key);
                form.error = None;
            }
        },
    }

    app.routing.rule_form = Some(form);
    KeyOutcome::Handled
}

fn form_kind_str(form: &RuleForm) -> &str {
    form.custom_kind
        .as_deref()
        .unwrap_or_else(|| RULE_KINDS.get(form.kind_idx).map_or("domain_suffix", |m| m.kind))
}

fn next_inbound(cur: Inbound) -> Inbound {
    let idx = SIM_INBOUNDS.iter().position(|&i| i == cur).unwrap_or(0);
    SIM_INBOUNDS[(idx + 1) % SIM_INBOUNDS.len()]
}

fn prev_inbound(cur: Inbound) -> Inbound {
    let idx = SIM_INBOUNDS.iter().position(|&i| i == cur).unwrap_or(0);
    SIM_INBOUNDS[(idx + SIM_INBOUNDS.len() - 1) % SIM_INBOUNDS.len()]
}

fn inbound_label(inbound: Inbound) -> &'static str {
    match inbound {
        Inbound::Socks5 => "Socks5",
        Inbound::HttpConnect => "HttpConnect",
        Inbound::Tun => "Tun",
        Inbound::Mixed => "Mixed",
        Inbound::Tproxy => "Tproxy",
        Inbound::Redirect => "Redirect",
        Inbound::ProcessCapture => "ProcessCapture",
    }
}

fn dispatch_explain_route(app: &mut AppState) {
    let Some(instance) = app.active_instance_name().map(str::to_owned) else {
        app.set_toast(
            false,
            tr(app.lang, "未选择 Core 实例", "No Core instance selected"),
        );
        return;
    };
    if app.active_kind() != Some(CoreKind::Core) {
        app.set_toast(
            false,
            tr(
                app.lang,
                "仅 Core 实例支持路由匹配模拟",
                "Route simulation requires a Core instance",
            ),
        );
        return;
    }
    let raw_target = app.routing.sim_target.0.text.trim();
    if raw_target.is_empty() {
        app.set_toast(
            false,
            tr(app.lang, "请输入目标 host[:port]", "Target host[:port] is required"),
        );
        return;
    }
    let (host, port) = match parse_host_port(raw_target, 443) {
        Ok(pair) => pair,
        Err(msg) => {
            app.set_toast(false, msg);
            return;
        }
    };
    let destination_ip = host.parse::<IpAddr>().ok();
    let proc_raw = app.routing.sim_process.text.trim();
    let process = if proc_raw.is_empty() {
        None
    } else {
        let name = proc_raw
            .rsplit(['/', '\\'])
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(proc_raw)
            .to_owned();
        let path = if proc_raw.contains(['/', '\\']) {
            proc_raw.to_owned()
        } else {
            String::new()
        };
        Some(ProcessInfo { pid: 0, name, path })
    };

    app.send(UiCommand::ExplainRoute {
        instance,
        request: RouteRequest {
            destination_ip,
            target: Target { host, port },
            network: app.routing.sim_network.0,
            inbound: app.routing.sim_inbound.0,
            process,
        },
    });
}

fn parse_host_port(input: &str, default_port: u16) -> Result<(String, u16), String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("Target host is required".into());
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some((host, after)) = rest.split_once(']') {
            if host.trim().is_empty() {
                return Err("Target host is required".into());
            }
            let port = if let Some(p) = after.strip_prefix(':') {
                let parsed = p.parse::<u16>().map_err(|_| "Invalid port".to_owned())?;
                if parsed == 0 {
                    return Err("Port must be nonzero".into());
                }
                parsed
            } else if after.is_empty() {
                default_port
            } else {
                return Err("Invalid bracketed target".into());
            };
            return Ok((host.trim().to_owned(), port));
        }
        return Err("Unclosed IPv6 bracket".into());
    }
    if trimmed.parse::<IpAddr>().is_ok() {
        return Ok((trimmed.to_owned(), default_port));
    }
    if trimmed.matches(':').count() == 1 {
        if let Some((host, p)) = trimmed.split_once(':') {
            if host.trim().is_empty() {
                return Err("Target host is required".into());
            }
            let port = p.parse::<u16>().map_err(|_| "Invalid port".to_owned())?;
            if port == 0 {
                return Err("Port must be nonzero".into());
            }
            return Ok((host.trim().to_owned(), port));
        }
    }
    if trimmed.contains(':') {
        return Err("Wrap IPv6 literal in [...] when adding :port".into());
    }
    Ok((trimmed.to_owned(), default_port))
}

fn action_presets(app: &AppState) -> Vec<String> {
    let mut presets = vec![
        "direct".to_owned(),
        "block".to_owned(),
        "proxy:PROXY".to_owned(),
    ];
    let mut seen: HashSet<String> = presets.iter().cloned().collect();
    if let Some(snap) = app.snapshot() {
        for g in &snap.groups {
            let s = format!("proxy:{}", g.name);
            if seen.insert(s.clone()) {
                presets.push(s);
            }
        }
    }
    for tag in &app.node_tags {
        let s = format!("proxy:{tag}");
        if seen.insert(s.clone()) {
            presets.push(s);
        }
    }
    presets
}

fn reload_routing_doc(app: &mut AppState) {
    let Some(instance) = app.active_instance_name().map(str::to_owned) else {
        app.set_toast(false, tr(app.lang, "未选择实例", "No instance selected"));
        return;
    };
    app.send(UiCommand::LoadRoutingDoc { instance });
}

fn save_routing_doc(app: &mut AppState) {
    let Some(loaded) = &app.routing_doc else {
        app.set_toast(
            false,
            tr(app.lang, "尚未加载 .routing.toml", "Routing document not loaded"),
        );
        return;
    };
    if app.active_instance.as_deref() != Some(loaded.instance.as_str()) {
        app.set_toast(
            false,
            tr(
                app.lang,
                "路由配置与当前选中实例不匹配，请先刷新加载",
                "Routing document belongs to another instance; reload before saving",
            ),
        );
        return;
    }
    if !loaded.writable {
        app.set_toast(
            false,
            tr(app.lang, "路由配置为只读", "Routing document is read-only"),
        );
        return;
    }
    let doc_result: Result<String, String> = {
        let cache = app.routing.editor_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(err) = &cache.parse_error {
            Err(err.clone())
        } else if let Some(doc) = &cache.doc {
            Ok(doc.to_string())
        } else {
            Err(tr(app.lang, "没有可保存的 TOML 文档", "No parsed TOML document").to_owned())
        }
    };
    let text = match doc_result {
        Ok(t) => t,
        Err(msg) => {
            app.set_toast(false, msg);
            return;
        }
    };
    if let Err(err) = validate_routing_text(&text) {
        app.set_toast(false, format!("{err:#}"));
        return;
    }
    app.send(UiCommand::SaveRouting {
        instance: loaded.instance.clone(),
        original: loaded.original.clone(),
        text,
    });
}

fn open_raw_routing_editor(app: &mut AppState) {
    let Some(mut doc) = app.routing_doc.clone() else {
        app.set_toast(
            false,
            tr(app.lang, "尚未加载 .routing.toml", "Routing document not loaded"),
        );
        return;
    };
    let dirty_text = {
        let cache = app.routing.editor_cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache.dirty {
            cache.doc.as_ref().map(ToString::to_string)
        } else {
            None
        }
    };
    if let Some(txt) = dirty_text {
        doc.text = txt;
    }
    app.open_text_editor(doc);
}

fn open_add_rule_form(app: &mut AppState) {
    if !ensure_editable_doc(app) {
        return;
    }
    let default_act = {
        let cache = app.routing.editor_cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache.default_action.is_empty() {
            "proxy:PROXY".to_owned()
        } else {
            cache.default_action.clone()
        }
    };
    let mut act_input = TextInput::new(default_act);
    act_input.replace = false;
    app.routing.rule_form = Some(RuleForm {
        edit_index: None,
        step: RuleFormStep::Kind,
        kind_idx: 0,
        custom_kind: None,
        value: TextInput::default(),
        action: act_input,
        error: None,
    });
}

fn open_edit_rule_form(app: &mut AppState) {
    if !ensure_editable_doc(app) {
        return;
    }
    let visible = visible_rules_snapshot(app);
    let Some((real_idx, rule)) = visible.get(app.routing.selected_rule).cloned() else {
        app.set_toast(
            false,
            tr(app.lang, "没有可编辑的规则", "No rule selected to edit"),
        );
        return;
    };
    let (kind_idx, custom_kind) = match RULE_KINDS.iter().position(|m| m.kind == rule.kind) {
        Some(idx) => (idx, None),
        None => (0, Some(rule.kind)),
    };
    let mut val = TextInput::new(rule.value);
    val.replace = false;
    let mut act = TextInput::new(rule.action);
    act.replace = false;
    app.routing.rule_form = Some(RuleForm {
        edit_index: Some(real_idx),
        step: RuleFormStep::Value,
        kind_idx,
        custom_kind,
        value: val,
        action: act,
        error: None,
    });
}

fn open_default_action_editor(app: &mut AppState) {
    if !ensure_editable_doc(app) {
        return;
    }
    let cur = {
        let cache = app.routing.editor_cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache.default_action.is_empty() {
            "direct".to_owned()
        } else {
            cache.default_action.clone()
        }
    };
    let mut input = TextInput::new(cur);
    input.replace = false;
    app.routing.default_action_input = Some((input, None));
}

fn toggle_direct_local(app: &mut AppState) {
    if !ensure_editable_doc(app) {
        return;
    }
    let res = {
        let mut cache = app.routing.editor_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(doc) = cache.doc.as_mut() {
            let next = apply_toggle_direct_local(doc);
            refresh_cache_summary(&mut cache);
            cache.dirty = true;
            Ok(next)
        } else {
            Err("No parsed document".to_owned())
        }
    };
    if let Err(msg) = res {
        app.set_toast(false, msg);
    }
}

fn delete_selected_rule(app: &mut AppState) {
    if !ensure_editable_doc(app) {
        return;
    }
    let visible = visible_rules_snapshot(app);
    let Some((real_idx, _)) = visible.get(app.routing.selected_rule).cloned() else {
        return;
    };
    let res = {
        let mut cache = app.routing.editor_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(doc) = cache.doc.as_mut() {
            match apply_delete_rule(doc, real_idx) {
                Ok(()) => {
                    refresh_cache_summary(&mut cache);
                    cache.dirty = true;
                    Ok(())
                }
                Err(e) => Err(e),
            }
        } else {
            Err("No parsed document".into())
        }
    };
    match res {
        Ok(()) => {
            let new_len = visible_rules_snapshot(app).len();
            if new_len == 0 {
                app.routing.selected_rule = 0;
            } else {
                app.routing.selected_rule = app.routing.selected_rule.min(new_len - 1);
            }
        }
        Err(e) => app.set_toast(false, e),
    }
}

fn move_selected_rule(app: &mut AppState, delta: isize) {
    if !ensure_editable_doc(app) {
        return;
    }
    if !app.routing.filter.text.trim().is_empty() {
        app.set_toast(
            false,
            tr(
                app.lang,
                "请先按 Esc 清除过滤后再调整规则顺序",
                "Clear filter (Esc) before reordering rules",
            ),
        );
        return;
    }
    let cur = app.routing.selected_rule;
    let total = {
        let cache = app.routing.editor_cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.rules.len()
    };
    if total < 2 || cur >= total {
        return;
    }
    let target = if delta < 0 {
        if cur == 0 {
            return;
        }
        cur - 1
    } else {
        if cur + 1 >= total {
            return;
        }
        cur + 1
    };
    let res = {
        let mut cache = app.routing.editor_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(doc) = cache.doc.as_mut() {
            match apply_move_rule(doc, cur, target) {
                Ok(()) => {
                    refresh_cache_summary(&mut cache);
                    cache.dirty = true;
                    Ok(())
                }
                Err(e) => Err(e),
            }
        } else {
            Err("No parsed document".into())
        }
    };
    match res {
        Ok(()) => app.routing.selected_rule = target,
        Err(e) => app.set_toast(false, e),
    }
}

fn commit_rule_form(
    app: &AppState,
    edit_index: Option<usize>,
    kind: &str,
    value: &str,
    action: &str,
) -> Result<usize, String> {
    let target_real_idx = {
        let mut cache = app.routing.editor_cache.lock().unwrap_or_else(|e| e.into_inner());
        let Some(doc) = cache.doc.as_mut() else {
            return Err(tr(
                app.lang,
                "未加载有效的 .routing.toml",
                "No valid .routing.toml loaded",
            )
            .to_owned());
        };
        let real_idx = match edit_index {
            Some(idx) => {
                apply_edit_rule(doc, idx, kind, value, action)?;
                idx
            }
            None => apply_add_rule(doc, kind, value, action)?,
        };
        refresh_cache_summary(&mut cache);
        cache.dirty = true;
        real_idx
    };
    let vis = visible_rules_snapshot(app);
    Ok(vis
        .iter()
        .position(|(ri, _)| *ri == target_real_idx)
        .unwrap_or_else(|| vis.len().saturating_sub(1)))
}

fn ensure_editable_doc(app: &mut AppState) -> bool {
    let (has_doc, err) = {
        let cache = app.routing.editor_cache.lock().unwrap_or_else(|e| e.into_inner());
        (cache.doc.is_some(), cache.parse_error.clone())
    };
    if let Some(e) = err {
        if !has_doc {
            app.set_toast(false, e);
            return false;
        }
    }
    if !has_doc {
        app.set_toast(
            false,
            tr(
                app.lang,
                "请先加载 .routing.toml 配置",
                "Load .routing.toml first",
            ),
        );
        return false;
    }
    if app.routing_doc.as_ref().is_some_and(|d| !d.writable) {
        app.set_toast(
            false,
            tr(app.lang, "路由配置为只读", "Routing document is read-only"),
        );
        return false;
    }
    true
}

fn has_parsed_doc(app: &AppState) -> bool {
    app.routing.editor_cache.lock().unwrap_or_else(|e| e.into_inner()).doc.is_some()
}

fn visible_rules_snapshot(app: &AppState) -> Vec<(usize, ParsedRule)> {
    let q = app.routing.filter.text.trim().to_ascii_lowercase();
    let cache = app.routing.editor_cache.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .rules
        .iter()
        .enumerate()
        .filter(|(idx, r)| {
            if q.is_empty() {
                return true;
            }
            let num = (idx + 1).to_string();
            num.contains(&q)
                || r.kind.to_ascii_lowercase().contains(&q)
                || r.value.to_ascii_lowercase().contains(&q)
                || r.action.to_ascii_lowercase().contains(&q)
        })
        .map(|(i, r)| (i, r.clone()))
        .collect()
}

fn sync_routing_doc(app: &AppState) {
    let mut cache = app
        .routing
        .editor_cache
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let doc_for_active = app
        .routing_doc
        .as_ref()
        .filter(|d| app.active_instance.as_deref() == Some(d.instance.as_str()));
    match doc_for_active {
        None => {
            if cache.synced_seq != app.routing_doc_seq
                || cache.doc.is_some()
                || cache.parse_error != app.routing_doc_error
            {
                cache.synced_seq = app.routing_doc_seq;
                cache.synced_identity = None;
                cache.doc = None;
                cache.rules.clear();
                cache.rule_sets.clear();
                cache.direct_local = true;
                cache.default_action.clear();
                cache.dirty = false;
                cache.parse_error = app.routing_doc_error.clone();
            }
        }
        Some(loaded) => {
            let id = (loaded.instance.clone(), loaded.revision.clone());
            let should_reload = cache.synced_seq != app.routing_doc_seq
                || (!cache.dirty && cache.synced_identity.as_ref() != Some(&id))
                || (!cache.dirty && cache.doc.is_none() && cache.parse_error.is_none());
            if should_reload {
                load_cache_from_doc(&mut cache, loaded, app.routing_doc_seq);
            }
        }
    }
}

fn load_cache_from_doc(cache: &mut RoutingEditorCache, loaded: &LoadedDoc, seq: u64) {
    cache.synced_seq = seq;
    cache.synced_identity = Some((loaded.instance.clone(), loaded.revision.clone()));
    cache.dirty = false;
    match loaded.text.parse::<DocumentMut>() {
        Ok(doc) => {
            cache.doc = Some(doc);
            refresh_cache_summary(cache);
        }
        Err(err) => {
            cache.doc = None;
            cache.rules.clear();
            cache.rule_sets.clear();
            cache.direct_local = true;
            cache.default_action.clear();
            cache.parse_error = Some(format!("TOML syntax error: {err}"));
        }
    }
}

fn refresh_cache_summary(cache: &mut RoutingEditorCache) {
    let Some(doc) = cache.doc.as_ref() else {
        cache.rules.clear();
        cache.rule_sets.clear();
        return;
    };
    let mut err: Option<String> = None;

    cache.direct_local = match doc.get("direct_local") {
        None => true,
        Some(item) => match item.as_bool() {
            Some(b) => b,
            None => {
                err = Some("direct_local must be a boolean".into());
                true
            }
        },
    };

    cache.default_action = match doc.get("default_action") {
        None => String::new(),
        Some(item) => match item.as_str() {
            Some(s) => s.to_owned(),
            None => {
                err.get_or_insert_with(|| "default_action must be a string".into());
                item.to_string().trim().to_owned()
            }
        },
    };

    cache.rule_sets = doc
        .get("rule_sets")
        .and_then(Item::as_table_like)
        .map(|tbl| tbl.iter().map(|(k, _)| k.to_owned()).collect())
        .unwrap_or_default();

    cache.rules.clear();
    match doc.get("rules") {
        None => {}
        Some(Item::ArrayOfTables(aot)) => {
            for tbl in aot.iter() {
                cache.rules.push(extract_rule_fields(tbl));
            }
        }
        Some(Item::Value(Value::Array(arr))) => {
            for val in arr.iter() {
                if let Some(it) = val.as_inline_table() {
                    cache.rules.push(extract_rule_fields(it));
                } else {
                    err.get_or_insert_with(|| "rules entries must be tables".into());
                }
            }
        }
        Some(_) => {
            err.get_or_insert_with(|| "\"rules\" must be [[rules]] array of tables".into());
        }
    }
    cache.parse_error = err;
}

fn item_display(item: Option<&Item>) -> String {
    match item {
        None => String::new(),
        Some(it) => {
            if let Some(s) = it.as_str() {
                s.to_owned()
            } else if let Some(i) = it.as_integer() {
                i.to_string()
            } else if let Some(b) = it.as_bool() {
                b.to_string()
            } else {
                it.to_string().trim().to_owned()
            }
        }
    }
}

fn extract_rule_fields(table: &dyn TableLike) -> ParsedRule {
    ParsedRule {
        kind: item_display(table.get("kind")),
        value: item_display(table.get("value")),
        action: item_display(table.get("action")),
    }
}

fn set_table_string(table: &mut dyn TableLike, key: &str, val: &str) {
    if let Some(Item::Value(existing)) = table.get_mut(key) {
        let mut replacement = Value::from(val);
        *replacement.decor_mut() = existing.decor().clone();
        *existing = replacement;
    } else {
        table.insert(key, toml_edit::value(val));
    }
}

fn set_table_bool(table: &mut dyn TableLike, key: &str, val: bool) {
    if let Some(Item::Value(existing)) = table.get_mut(key) {
        let mut replacement = Value::from(val);
        *replacement.decor_mut() = existing.decor().clone();
        *existing = replacement;
    } else {
        table.insert(key, toml_edit::value(val));
    }
}

fn shift_positions_above(table: &mut Table, threshold: isize) {
    for (_, item) in table.iter_mut() {
        if let Some(child) = item.as_table_mut() {
            if let Some(pos) = child.position() {
                if pos > threshold {
                    child.set_position(Some(pos + 1));
                }
            }
            shift_positions_above(child, threshold);
        } else if let Some(aot) = item.as_array_of_tables_mut() {
            for child in aot.iter_mut() {
                if let Some(pos) = child.position() {
                    if pos > threshold {
                        child.set_position(Some(pos + 1));
                    }
                }
                shift_positions_above(child, threshold);
            }
        }
    }
}

fn renumber_positions(table: &mut Table, cursor: &mut isize) {
    table.set_position(Some(*cursor));
    *cursor += 1;
    for (_, item) in table.iter_mut() {
        if let Some(child) = item.as_table_mut() {
            renumber_positions(child, cursor);
        } else if let Some(aot) = item.as_array_of_tables_mut() {
            for child in aot.iter_mut() {
                renumber_positions(child, cursor);
            }
        }
    }
}

fn apply_add_rule(
    doc: &mut DocumentMut,
    kind: &str,
    value: &str,
    action: &str,
) -> Result<usize, String> {
    if doc.get("rules").is_none() {
        doc.insert("rules", Item::ArrayOfTables(ArrayOfTables::new()));
    }
    let max_rule_pos = doc
        .get("rules")
        .and_then(Item::as_array_of_tables)
        .and_then(|aot| aot.iter().filter_map(|t| t.position()).max());
    if let Some(max_pos) = max_rule_pos {
        shift_positions_above(doc.as_table_mut(), max_pos);
    }
    match doc.get_mut("rules") {
        Some(Item::ArrayOfTables(aot)) => {
            let mut tbl = Table::new();
            tbl.insert("kind", toml_edit::value(kind));
            tbl.insert("value", toml_edit::value(value));
            tbl.insert("action", toml_edit::value(action));
            if let Some(max_pos) = max_rule_pos {
                tbl.set_position(Some(max_pos + 1));
            }
            aot.push(tbl);
            Ok(aot.len() - 1)
        }
        Some(Item::Value(Value::Array(arr))) => {
            let mut it = InlineTable::new();
            it.insert("kind", Value::from(kind));
            it.insert("value", Value::from(value));
            it.insert("action", Value::from(action));
            arr.push(it);
            Ok(arr.len() - 1)
        }
        _ => Err("\"rules\" must be [[rules]] array of tables".into()),
    }
}

fn apply_edit_rule(
    doc: &mut DocumentMut,
    index: usize,
    kind: &str,
    value: &str,
    action: &str,
) -> Result<(), String> {
    match doc.get_mut("rules") {
        Some(Item::ArrayOfTables(aot)) => {
            let tbl = aot
                .get_mut(index)
                .ok_or_else(|| "Rule index out of bounds".to_owned())?;
            set_table_string(tbl, "kind", kind);
            set_table_string(tbl, "value", value);
            set_table_string(tbl, "action", action);
            Ok(())
        }
        Some(Item::Value(Value::Array(arr))) => {
            let it = arr
                .get_mut(index)
                .and_then(|v| v.as_inline_table_mut())
                .ok_or_else(|| "Rule index out of bounds".to_owned())?;
            set_table_string(it, "kind", kind);
            set_table_string(it, "value", value);
            set_table_string(it, "action", action);
            Ok(())
        }
        _ => Err("\"rules\" must be [[rules]] array of tables".into()),
    }
}

fn apply_delete_rule(doc: &mut DocumentMut, index: usize) -> Result<(), String> {
    match doc.get_mut("rules") {
        Some(Item::ArrayOfTables(aot)) => {
            if index >= aot.len() {
                return Err("Rule index out of bounds".into());
            }
            aot.remove(index);
            Ok(())
        }
        Some(Item::Value(Value::Array(arr))) => {
            if index >= arr.len() {
                return Err("Rule index out of bounds".into());
            }
            arr.remove(index);
            Ok(())
        }
        _ => Err("\"rules\" must be [[rules]] array of tables".into()),
    }
}

fn apply_move_rule(doc: &mut DocumentMut, from: usize, to: usize) -> Result<(), String> {
    if from == to {
        return Ok(());
    }
    let need_renumber = match doc.get_mut("rules") {
        Some(Item::ArrayOfTables(aot)) => {
            if from >= aot.len() || to >= aot.len() {
                return Err("Rule index out of bounds".into());
            }
            let (lo, hi) = if from < to { (from, to) } else { (to, from) };
            let mut iter = aot.iter_mut();
            let a = iter.nth(lo).ok_or_else(|| "Missing rule".to_owned())?;
            let b = iter
                .nth(hi - lo - 1)
                .ok_or_else(|| "Missing rule".to_owned())?;
            let pos_a = a.position();
            let pos_b = b.position();
            std::mem::swap(a, b);
            match (pos_a, pos_b) {
                (Some(pa), Some(pb)) => {
                    a.set_position(Some(pa));
                    b.set_position(Some(pb));
                    false
                }
                (None, None) => false,
                _ => true,
            }
        }
        Some(Item::Value(Value::Array(arr))) => {
            if from >= arr.len() || to >= arr.len() {
                return Err("Rule index out of bounds".into());
            }
            let item = arr.remove(from);
            arr.insert(to, item);
            false
        }
        _ => return Err("\"rules\" must be [[rules]] array of tables".into()),
    };
    if need_renumber {
        renumber_positions(doc.as_table_mut(), &mut 0);
    }
    Ok(())
}

fn apply_toggle_direct_local(doc: &mut DocumentMut) -> bool {
    let current = doc
        .get("direct_local")
        .and_then(Item::as_bool)
        .unwrap_or(true);
    let next = !current;
    set_table_bool(doc.as_table_mut(), "direct_local", next);
    next
}

// ============================================================================
// Sub-view B: Isolated Network Diagnostics
// ============================================================================

fn diag_config_height(area: Rect) -> u16 {
    if area.height < 9 {
        return 0;
    }
    let desired = if area.width < 104 { 6 } else { 5 };
    desired.min(area.height.saturating_sub(4))
}

fn split_diag_layout(area: Rect) -> (Rect, Rect) {
    let cfg_h = diag_config_height(area);
    if cfg_h < 4 {
        return (Rect::default(), area);
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(cfg_h), Constraint::Min(1)])
        .split(area);
    (chunks[0], chunks[1])
}

fn build_diag_hitboxes(app: &AppState, area: Rect, hitboxes: &mut Vec<Hitbox>) {
    let (cfg_rect, _) = split_diag_layout(area);
    if cfg_rect.height >= 4 && cfg_rect.width >= 6 {
        let inner = Rect::new(
            cfg_rect.x.saturating_add(1),
            cfg_rect.y.saturating_add(1),
            cfg_rect.width.saturating_sub(2),
            cfg_rect.height.saturating_sub(2),
        );
        let _ = build_diag_config_lines(app, inner, hitboxes);
    }
}

fn render_diag_subview(
    app: &AppState,
    frame: &mut Frame<'_>,
    area: Rect,
    hitboxes: &mut Vec<Hitbox>,
) {
    let (cfg_rect, res_rect) = split_diag_layout(area);
    if cfg_rect.height >= 4 {
        render_diag_config_card(app, frame, cfg_rect, hitboxes);
    }
    render_diag_results_card(app, frame, res_rect);
}

fn render_diag_config_card(
    app: &AppState,
    frame: &mut Frame<'_>,
    area: Rect,
    hitboxes: &mut Vec<Hitbox>,
) {
    let t = &app.theme;
    let l = app.lang;
    let focused = app.routing.diag_focus != DiagFocus::Results;
    let title = tr(
        l,
        " 网络诊断配置 Network Diagnostics (astra-nettool) ",
        " Network Diagnostics Configuration (astra-nettool) ",
    );
    let block = t.panel_block(title, focused);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let lines = build_diag_config_lines(app, inner, hitboxes);
    frame.render_widget(Paragraph::new(lines).style(t.surface_style()), inner);
}

fn build_diag_config_lines(
    app: &AppState,
    inner: Rect,
    hitboxes: &mut Vec<Hitbox>,
) -> Vec<Line<'static>> {
    let t = &app.theme;
    let l = app.lang;
    let st = &app.routing;
    let max_x = inner.x.saturating_add(inner.width);
    let narrow = inner.width < 102;

    // Row 0: Probe Type pills + Target Input (+ Run/Cancel if wide)
    let mut row0 = Vec::new();
    let mut x0 = inner.x;
    let y0 = inner.y;

    for kind in DiagProbeKind::ALL {
        let active = st.diag_probe == kind;
        let focused = st.diag_focus == DiagFocus::Probe && active;
        let style = if focused {
            t.selection_style()
        } else {
            t.pill_style(active)
        };
        push_pill(
            format!(" {} ", kind.label()),
            style,
            Some(HitTarget::SelectDiagProbe(kind)),
            &mut x0,
            y0,
            max_x,
            &mut row0,
            hitboxes,
        );
        push_pill(
            " ".into(),
            t.surface_style(),
            None,
            &mut x0,
            y0,
            max_x,
            &mut row0,
            hitboxes,
        );
    }

    let target_focused = st.diag_focus == DiagFocus::Target;
    let target_lbl = match st.diag_probe {
        DiagProbeKind::Http => "URL ",
        DiagProbeKind::Dns => tr(l, "域名 ", "Name "),
        _ => tr(l, "目标 ", "Target "),
    };
    push_pill(
        target_lbl.into(),
        if target_focused {
            t.accent_style()
        } else {
            t.muted_style()
        },
        Some(HitTarget::FocusDiagTarget),
        &mut x0,
        y0,
        max_x,
        &mut row0,
        hitboxes,
    );
    let run_running = app.active_diag_op.is_some();
    let run_label = if run_running {
        format!(" ■ {} ", tr(l, "取消(c)", "Cancel(c)"))
    } else {
        format!(" ▶ {} ", tr(l, "诊断(x)", "Run(x)"))
    };
    let reserve_run = if narrow { 2 } else { display_width(&run_label) + 4 };
    let target_w = max_x
        .saturating_sub(x0)
        .saturating_sub(reserve_run as u16)
        .clamp(10, 36) as usize;
    push_input_box(
        &st.diag_target.0,
        target_focused,
        target_w,
        st.diag_probe.default_target(),
        HitTarget::FocusDiagTarget,
        t,
        &mut x0,
        y0,
        max_x,
        &mut row0,
        hitboxes,
    );
    if !narrow {
        push_pill(
            "  ".into(),
            t.surface_style(),
            None,
            &mut x0,
            y0,
            max_x,
            &mut row0,
            hitboxes,
        );
        push_run_cancel_pill(app, &run_label, &mut x0, y0, max_x, &mut row0, hitboxes);
    }

    let mut lines = vec![Line::from(row0)];
    if inner.height < 2 {
        return lines;
    }

    // Row 1: Egress + Preset + Family (+ DNS/HTTP sub-options if wide)
    let y1 = inner.y.saturating_add(1);
    let mut row1 = Vec::new();
    let mut x1 = inner.x;

    let egress_focused = st.diag_focus == DiagFocus::Egress;
    let egress_text = format!(" {}: {} ", tr(l, "出口(g)", "Egress(g)"), st.diag_egress.0);
    push_pill(
        egress_text,
        if egress_focused {
            t.pill_style(true)
        } else {
            t.surface_alt_style()
        },
        Some(HitTarget::CycleDiagEgress),
        &mut x1,
        y1,
        max_x,
        &mut row1,
        hitboxes,
    );
    push_pill(
        " ".into(),
        t.surface_style(),
        None,
        &mut x1,
        y1,
        max_x,
        &mut row1,
        hitboxes,
    );

    let preset_focused = st.diag_focus == DiagFocus::Preset;
    push_pill(
        format!(
            " {}: {} ",
            tr(l, "预设(w)", "Preset(w)"),
            st.diag_preset.label(st.diag_probe)
        ),
        if preset_focused {
            t.pill_style(true)
        } else {
            t.surface_alt_style()
        },
        Some(HitTarget::CycleDiagPreset),
        &mut x1,
        y1,
        max_x,
        &mut row1,
        hitboxes,
    );
    push_pill(
        " ".into(),
        t.surface_style(),
        None,
        &mut x1,
        y1,
        max_x,
        &mut row1,
        hitboxes,
    );

    let fam_focused = st.diag_focus == DiagFocus::Family;
    push_pill(
        format!(" {} ", st.diag_family.label()),
        if fam_focused {
            t.pill_style(true)
        } else {
            t.surface_alt_style()
        },
        Some(HitTarget::CycleDiagFamily),
        &mut x1,
        y1,
        max_x,
        &mut row1,
        hitboxes,
    );

    if !narrow {
        append_probe_extra_pills(app, &mut x1, y1, max_x, &mut row1, hitboxes);
        push_pill(
            " ".into(),
            t.surface_style(),
            None,
            &mut x1,
            y1,
            max_x,
            &mut row1,
            hitboxes,
        );
        push_pill(
            " ↻(r) ".into(),
            t.muted_style(),
            Some(HitTarget::RefreshDiagMeta),
            &mut x1,
            y1,
            max_x,
            &mut row1,
            hitboxes,
        );
    }
    lines.push(Line::from(row1));

    if narrow && inner.height >= 3 {
        let y2 = inner.y.saturating_add(2);
        let mut row2 = Vec::new();
        let mut x2 = inner.x;
        push_run_cancel_pill(app, &run_label, &mut x2, y2, max_x, &mut row2, hitboxes);
        push_pill(
            " ".into(),
            t.surface_style(),
            None,
            &mut x2,
            y2,
            max_x,
            &mut row2,
            hitboxes,
        );
        append_probe_extra_pills(app, &mut x2, y2, max_x, &mut row2, hitboxes);
        push_pill(
            " ↻(r) ".into(),
            t.muted_style(),
            Some(HitTarget::RefreshDiagMeta),
            &mut x2,
            y2,
            max_x,
            &mut row2,
            hitboxes,
        );
        lines.push(Line::from(row2));
    }

    // Bottom info row inside config card
    if lines.len() < inner.height as usize {
        let note = match st.diag_probe {
            DiagProbeKind::Trace if matches!(st.diag_egress.0, Egress::System) => tr(
                l,
                "提示: Trace 需选择物理网卡 iface 或 bound DIRECT 出口 (按 g 切换)",
                "Note: Trace requires a physical interface or bound DIRECT egress (press g)",
            ),
            DiagProbeKind::Trace => tr(
                l,
                "Trace 每跳超时上限 1000ms · 按 x 运行 / c 或 Esc 取消",
                "Trace timeout capped at 1000ms/probe · x Run / c or Esc Cancel",
            ),
            DiagProbeKind::Dns => tr(
                l,
                "支持域名或 name@server · d 切换记录类型 · u 切换 DNS 服务器",
                "Enter name or name@server · d cycle record · u cycle DNS server",
            ),
            _ => tr(
                l,
                "f 编辑目标 · p 探针 · g 出口 · w 预设 · x 运行 · c/Esc 取消",
                "f Target · p Probe · g Egress · w Preset · x Run · c/Esc Cancel",
            ),
        };
        lines.push(Line::styled(
            truncate_display(note, inner.width as usize),
            if st.diag_probe == DiagProbeKind::Trace
                && matches!(st.diag_egress.0, Egress::System)
            {
                t.warning_style()
            } else {
                t.muted_style()
            },
        ));
    }

    lines
}

fn push_run_cancel_pill(
    app: &AppState,
    label: &str,
    x: &mut u16,
    y: u16,
    max_x: u16,
    spans: &mut Vec<Span<'static>>,
    hitboxes: &mut Vec<Hitbox>,
) {
    let t = &app.theme;
    let running = app.active_diag_op.is_some();
    let focused = app.routing.diag_focus == DiagFocus::RunBtn;
    let style = if running {
        if t.is_mono() {
            t.danger_style()
        } else {
            Style::default()
                .fg(t.bg)
                .bg(t.danger)
                .add_modifier(Modifier::BOLD)
        }
    } else if focused {
        t.pill_style(true)
    } else {
        t.badge_running()
    };
    push_pill(
        label.to_owned(),
        style,
        Some(HitTarget::RunOrCancelDiag),
        x,
        y,
        max_x,
        spans,
        hitboxes,
    );
}

fn append_probe_extra_pills(
    app: &AppState,
    x: &mut u16,
    y: u16,
    max_x: u16,
    spans: &mut Vec<Span<'static>>,
    hitboxes: &mut Vec<Hitbox>,
) {
    let t = &app.theme;
    let st = &app.routing;
    match st.diag_probe {
        DiagProbeKind::Dns => {
            let rec = DNS_RECORDS[st.diag_dns_record_idx % DNS_RECORDS.len()];
            let srv = DNS_SERVERS[st.diag_dns_server_idx % DNS_SERVERS.len()];
            push_pill(
                " ".into(),
                t.surface_style(),
                None,
                x,
                y,
                max_x,
                spans,
                hitboxes,
            );
            push_pill(
                format!(" Type:{rec} "),
                t.pill_style(st.diag_focus == DiagFocus::DnsRecord),
                Some(HitTarget::CycleDiagDnsRecord),
                x,
                y,
                max_x,
                spans,
                hitboxes,
            );
            push_pill(
                " ".into(),
                t.surface_style(),
                None,
                x,
                y,
                max_x,
                spans,
                hitboxes,
            );
            push_pill(
                format!(" @{srv} "),
                t.pill_style(st.diag_focus == DiagFocus::DnsServer),
                Some(HitTarget::CycleDiagDnsServer),
                x,
                y,
                max_x,
                spans,
                hitboxes,
            );
        }
        DiagProbeKind::Http => {
            let method = if st.diag_http_head { "HEAD" } else { "GET" };
            push_pill(
                " ".into(),
                t.surface_style(),
                None,
                x,
                y,
                max_x,
                spans,
                hitboxes,
            );
            push_pill(
                format!(" {method} "),
                t.pill_style(st.diag_focus == DiagFocus::HttpMethod),
                Some(HitTarget::ToggleDiagHttpMethod),
                x,
                y,
                max_x,
                spans,
                hitboxes,
            );
        }
        _ => {}
    }
}

fn render_diag_results_card(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    let t = &app.theme;
    let l = app.lang;
    let running = app.active_diag_op.is_some();
    let title = if running {
        format!(
            " {} {} {} ",
            app.spinner_char(),
            tr(l, "诊断执行中", "Diagnostics Running"),
            app.active_diag_op.as_deref().unwrap_or("")
        )
    } else {
        format!(" {} ", tr(l, "诊断结果 Results", "Diagnostic Results"))
    };
    let focused = app.routing.diag_focus == DiagFocus::Results;
    let block = t.panel_block(title, focused);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let items_snapshot = {
        app.routing.diag_cache.lock().unwrap_or_else(|e| e.into_inner()).items.clone()
    };

    if app.active_diag_op.is_none() && app.diag_report.is_none() && items_snapshot.is_empty() {
        let empty = vec![
            Line::styled(
                tr(
                    l,
                    "尚未运行诊断。配置上方参数后按 Enter 或 x 启动隔离网络诊断 (astra-nettool)。",
                    "No diagnostic run yet. Configure probe & egress above and press Enter or x.",
                ),
                t.muted_style(),
            ),
            Line::raw(""),
            Line::styled(
                tr(
                    l,
                    "支持: Ping (ICMP) · TCP 握手 · DNS 解析 · HTTP/HTTPS 时序 · 物理路由 Trace",
                    "Supports: Ping (ICMP) · TCP connect · DNS query · HTTP/HTTPS timings · Trace",
                ),
                t.info_style(),
            ),
        ];
        frame.render_widget(Paragraph::new(empty), inner);
        return;
    }

    let parsed = parse_diag_events(&items_snapshot);
    let mut header_lines = build_diag_summary_lines(app, &parsed, inner.width as usize);
    let header_h = (header_lines.len() as u16).min(inner.height);
    let header_rect = Rect::new(inner.x, inner.y, inner.width, header_h);
    header_lines.truncate(header_h as usize);
    frame.render_widget(Paragraph::new(header_lines), header_rect);

    let body_y = inner.y.saturating_add(header_h);
    let body_h = inner.height.saturating_sub(header_h);
    if body_h == 0 {
        return;
    }
    let body_rect = Rect::new(inner.x, body_y, inner.width, body_h);
    let detail_lines = build_diag_detail_lines(app, &parsed, inner.width as usize);
    let max_scroll = detail_lines.len().saturating_sub(body_h as usize);
    app.routing.diag_max_scroll.0.store(max_scroll, Ordering::Relaxed);
    let scroll = app.routing.diag_scroll.min(max_scroll);

    let visible_items: Vec<ListItem<'_>> = detail_lines
        .into_iter()
        .skip(scroll)
        .take(body_h as usize)
        .map(ListItem::new)
        .collect();
    if visible_items.is_empty() {
        let waiting = if running {
            format!("{} {}", app.spinner_char(), tr(l, "等待诊断事件...", "Waiting for diagnostic events..."))
        } else {
            tr(l, "无详细事件记录", "No detailed events recorded").into()
        };
        frame.render_widget(Paragraph::new(Line::styled(waiting, t.muted_style())), body_rect);
    } else {
        frame.render_widget(List::new(visible_items), body_rect);
    }
}

struct ParsedDiagStream {
    context: Option<DiagnosticContext>,
    started_note: Option<String>,
    started_probe: Option<String>,
    summary: Option<Summary>,
    trace_summary: Option<TraceSummary>,
    attempts: Vec<astra_model::nettool::Attempt>,
    events: Vec<(u32, Event)>,
    raw_lines: Vec<String>,
}

fn parse_diag_events(items: &[NetworkResult]) -> ParsedDiagStream {
    let mut out = ParsedDiagStream {
        context: None,
        started_note: None,
        started_probe: None,
        summary: None,
        trace_summary: None,
        attempts: Vec::new(),
        events: Vec::new(),
        raw_lines: Vec::new(),
    };
    for item in items {
        match serde_json::from_value::<Event>(item.data.clone()) {
            Ok(ev) => match ev {
                Event::Context(ctx) => out.context = Some(*ctx),
                Event::Started { probe, note, .. } => {
                    out.started_probe = Some(probe);
                    if !note.is_empty() {
                        out.started_note = Some(note);
                    }
                }
                Event::Summary(s) => out.summary = Some(s),
                Event::TraceSummary(ts) => out.trace_summary = Some(ts),
                Event::Attempt(a) => {
                    let seq = a.seq;
                    out.attempts.push(a.clone());
                    out.events.push((seq, Event::Attempt(a)));
                }
                other => {
                    let seq = event_seq(&other).unwrap_or(0);
                    out.events.push((seq, other));
                }
            },
            Err(_) => {
                out.raw_lines.push(item.data.to_string());
            }
        }
    }
    out
}

fn event_seq(ev: &Event) -> Option<u32> {
    match ev {
        Event::Dns { seq, .. }
        | Event::Resolution { seq, .. }
        | Event::Http { seq, .. }
        | Event::PublicIp { seq, .. }
        | Event::Trace { seq, .. }
        | Event::Echo { seq, .. }
        | Event::Tcp { seq, .. }
        | Event::Connection { seq, .. } => Some(*seq),
        Event::Attempt(a) => Some(a.seq),
        _ => None,
    }
}

fn build_diag_summary_lines(
    app: &AppState,
    parsed: &ParsedDiagStream,
    width: usize,
) -> Vec<Line<'static>> {
    let t = &app.theme;
    let l = app.lang;
    let mut lines = Vec::new();

    // Line 0: Report state + message + truncation/expiry note
    if let Some(report) = &app.diag_report {
        let state_style = diag_state_style(report, t);
        let state_txt = format!(" {:?} ", report.state);
        let mut msg = report.message.clone();
        if report.truncated {
            msg.push_str(tr(l, " [已截断]", " [truncated]"));
        }
        if report.expired {
            msg.push_str(tr(l, " [已过期]", " [expired]"));
        }
        let avail = width.saturating_sub(display_width(&state_txt) + 2);
        lines.push(Line::from(vec![
            Span::styled(state_txt, state_style),
            Span::raw(" "),
            Span::styled(truncate_display(&msg, avail), t.text_style()),
        ]));
    } else if let Some(op_id) = &app.active_diag_op {
        lines.push(Line::styled(
            truncate_display(
                &format!(
                    "{} {} ({op_id})...",
                    app.spinner_char(),
                    tr(l, "正在调度诊断任务", "Dispatching diagnostic job")
                ),
                width,
            ),
            t.accent_style(),
        ));
    }

    // Line 1: Context verification (egress, config_observation, interface, chain)
    if let Some(ctx) = &parsed.context {
        let obs_style = match ctx.config_observation.as_str() {
            "matched_running" => t.success_style(),
            "saved_not_applied" => t.warning_style(),
            _ => t.muted_style(),
        };
        let iface = ctx
            .effective_interface
            .as_deref()
            .unwrap_or("-");
        let chain = if ctx.selection_chain.is_empty() {
            String::new()
        } else {
            let hops: Vec<String> = ctx
                .selection_chain
                .iter()
                .map(|h| format!("{}→{}", h.group, h.selected))
                .collect();
            format!(" · {}", hops.join(" / "))
        };
        let left = format!(
            "{}: {} ({})  │  {}: {}",
            tr(l, "出口", "Egress"),
            ctx.actual_egress,
            ctx.egress_source,
            tr(l, "网卡", "Iface"),
            iface,
        );
        let cfg_prefix = format!("{}: ", tr(l, "配置校验", "Config"));
        let right = format!("{}{chain}", ctx.config_observation);
        let single_line_w =
            display_width(&left) + 5 + display_width(&cfg_prefix) + display_width(&right);
        if single_line_w <= width {
            lines.push(Line::from(vec![
                Span::styled(format!("{left}  │  {cfg_prefix}"), t.muted_style()),
                Span::styled(right, obs_style),
            ]));
        } else {
            lines.push(Line::styled(
                truncate_display(&left, width),
                t.muted_style(),
            ));
            let avail_r = width.saturating_sub(display_width(&cfg_prefix));
            lines.push(Line::from(vec![
                Span::styled(cfg_prefix, t.muted_style()),
                Span::styled(truncate_display(&right, avail_r), obs_style),
            ]));
        }
    } else if let Some(note) = &parsed.started_note {
        let probe = parsed.started_probe.as_deref().unwrap_or("Probe");
        lines.push(Line::styled(
            truncate_display(&format!("{probe} · {note}"), width),
            t.muted_style(),
        ));
    }

    // Line 2: Stats summary (Summary or live Attempts or TraceSummary)
    if let Some(ts) = &parsed.trace_summary {
        let reached_lbl = if ts.reached {
            tr(l, "已到达", "Reached")
        } else {
            tr(l, "未到达", "Unreached")
        };
        let reached_style = if ts.reached {
            t.success_style()
        } else {
            t.warning_style()
        };
        let summary_txt = format!(
            " · {} ({}) · {}/{} hops · {} probes · {}",
            ts.target, ts.family, ts.max_hops, ts.max_hops, ts.probes_sent, ts.message
        );
        let avail = width.saturating_sub(display_width(reached_lbl) + 2);
        lines.push(Line::from(vec![
            Span::styled(format!(" {reached_lbl} "), reached_style),
            Span::styled(truncate_display(&summary_txt, avail), t.text_style()),
        ]));
    } else {
        let live_summary = if parsed.summary.is_some() {
            parsed.summary.clone()
        } else if !parsed.attempts.is_empty() {
            Some(Summary::from_attempts(parsed.attempts.iter()))
        } else {
            None
        };
        if let Some(s) = live_summary {
            let loss = s.loss_percent();
            let loss_style = if loss == 0 {
                t.success_style()
            } else if loss < 100 {
                t.warning_style()
            } else {
                t.danger_style()
            };
            let rtt_part = format!(
                " · Min {} · Avg {} · Max {}",
                fmt_ms(s.min_ms),
                fmt_ms(s.avg_ms),
                fmt_ms(s.max_ms)
            );
            lines.push(Line::from(vec![
                Span::styled(
                    format!(" {}/{} ok ", s.received, s.sent),
                    t.info_style(),
                ),
                Span::styled(format!("Loss {loss}%"), loss_style),
                Span::styled(
                    truncate_display(&rtt_part, width.saturating_sub(24)),
                    t.text_style(),
                ),
            ]));
        }
    }

    lines.push(Line::styled(
        "─".repeat(width),
        t.border_style(false),
    ));
    lines
}

fn diag_state_style(report: &NetworkReport, t: &Theme) -> Style {
    use astra_ipc::management::v2::NetworkState;
    match report.state {
        NetworkState::Queued | NetworkState::Running => t.pill_style(true),
        NetworkState::Complete => t.badge_running(),
        NetworkState::Partial | NetworkState::Cancelled => {
            if t.is_mono() {
                t.warning_style()
            } else {
                Style::default()
                    .fg(t.bg)
                    .bg(t.warning)
                    .add_modifier(Modifier::BOLD)
            }
        }
        NetworkState::Failed | NetworkState::Interrupted => {
            if t.is_mono() {
                t.danger_style()
            } else {
                Style::default()
                    .fg(t.bg)
                    .bg(t.danger)
                    .add_modifier(Modifier::BOLD)
            }
        }
    }
}

fn build_diag_detail_lines(
    app: &AppState,
    parsed: &ParsedDiagStream,
    width: usize,
) -> Vec<Line<'static>> {
    let t = &app.theme;
    let mut specialized_seqs: HashSet<u32> = HashSet::new();
    for (seq, ev) in &parsed.events {
        if matches!(
            ev,
            Event::Tcp { .. } | Event::Dns { .. } | Event::Http { .. } | Event::Echo { .. }
        ) {
            specialized_seqs.insert(*seq);
        }
    }

    let mut lines = Vec::new();
    for (seq, ev) in &parsed.events {
        match ev {
            Event::Attempt(a) => {
                // Avoid duplicate line when Tcp/Dns/Http/Echo already logged that seq,
                // unless Attempt carries an error not otherwise shown.
                if specialized_seqs.contains(seq) && a.error.is_none() {
                    continue;
                }
                let style = match (&a.error, a.rtt_ms) {
                    (Some(_), _) => t.danger_style(),
                    (None, Some(ms)) => t.latency_style(Some(ms.round() as u64), Some(true)),
                    _ => t.muted_style(),
                };
                let rtt = fmt_ms(a.rtt_ms);
                let text = match &a.error {
                    Some(err) => format!("#{:<2} ERR  {err}", a.seq),
                    None => format!("#{:<2} {rtt:<8} {}", a.seq, a.detail),
                };
                lines.push(Line::styled(truncate_display(&text, width), style));
            }
            Event::Echo { seq, observation } => {
                let outcome = fmt_path_outcome(&observation.outcome);
                let rtt = fmt_ms(observation.rtt_ms);
                let from = observation.from.as_deref().unwrap_or(&observation.target);
                let ttl = observation
                    .ttl
                    .map(|v| format!(" ttl={v}"))
                    .unwrap_or_default();
                let verified = if observation.proves_reachability {
                    "✓"
                } else if observation.tun_local {
                    "TUN"
                } else {
                    "?"
                };
                let style = if observation.proves_reachability {
                    t.latency_style(observation.rtt_ms.map(|m| m.round() as u64), Some(true))
                } else if matches!(
                    observation.outcome,
                    PathOutcome::PermissionDenied | PathOutcome::Unavailable
                ) {
                    t.danger_style()
                } else {
                    t.warning_style()
                };
                let text = format!(
                    "ICMP #{seq:<2} [{verified}] {from}{ttl}  {rtt:<8} {outcome} · {}",
                    observation.message
                );
                lines.push(Line::styled(truncate_display(&text, width), style));
            }
            Event::Trace { seq: _, sample } => {
                let addr = sample.address.as_deref().unwrap_or("*");
                let rtt = fmt_ms(sample.rtt_ms);
                let outcome = fmt_path_outcome(&sample.outcome);
                let msg = sample
                    .message
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|s| format!(" · {s}"))
                    .unwrap_or_default();
                let style = match sample.outcome {
                    PathOutcome::Reply | PathOutcome::TimeExceeded => {
                        t.latency_style(sample.rtt_ms.map(|m| m.round() as u64), Some(true))
                    }
                    PathOutcome::NoResponse => t.muted_style(),
                    PathOutcome::PermissionDenied | PathOutcome::Unavailable => t.danger_style(),
                    _ => t.warning_style(),
                };
                let text = format!(
                    "Hop {:>2}.{:<1}  {:<22} {:<8} {outcome}{msg}",
                    sample.hop, sample.probe, addr, rtt
                );
                lines.push(Line::styled(truncate_display(&text, width), style));
            }
            Event::Tcp { seq, result } => {
                let rtt = fmt_ms(result.connect_ms);
                let ok = result.outcome == astra_model::nettool::ConnectionOutcome::Connected;
                let style = if ok {
                    t.latency_style(result.connect_ms.map(|m| m.round() as u64), Some(true))
                } else {
                    t.danger_style()
                };
                let text = format!(
                    "TCP #{seq:<2} {}:{}  {:?}  {rtt:<8} {}",
                    result.host, result.port, result.outcome, result.message
                );
                lines.push(Line::styled(truncate_display(&text, width), style));
            }
            Event::Dns { seq, detail } => match detail.as_ref() {
                DnsDetail::Response {
                    transport,
                    server,
                    rcode,
                    answer_count,
                    cname_chain,
                    ..
                } => {
                    let cnames = if cname_chain.is_empty() {
                        String::new()
                    } else {
                        format!(" · CNAME:{}", cname_chain.join("→"))
                    };
                    let style = if rcode == "NoError" {
                        t.success_style()
                    } else {
                        t.warning_style()
                    };
                    let text = format!(
                        "DNS #{seq:<2} {transport} @{server} → {rcode} ({answer_count} answers){cnames}"
                    );
                    lines.push(Line::styled(truncate_display(&text, width), style));
                }
                DnsDetail::Records { section, records } => {
                    for rec in records {
                        let text = format!(
                            "  [{section}] {} {} {}s {}",
                            rec.record_type, rec.name, rec.ttl, rec.text
                        );
                        lines.push(Line::styled(truncate_display(&text, width), t.text_style()));
                    }
                }
                DnsDetail::Retry { from, to, reason } => {
                    let text = format!("DNS #{seq:<2} retry {from}→{to}: {reason}");
                    lines.push(Line::styled(truncate_display(&text, width), t.warning_style()));
                }
                DnsDetail::Failure {
                    outcome,
                    message,
                    ..
                } => {
                    let text = format!("DNS #{seq:<2} FAIL ({outcome}): {message}");
                    lines.push(Line::styled(truncate_display(&text, width), t.danger_style()));
                }
            },
            Event::Http { seq, detail } => match detail.as_ref() {
                HttpDetail::Response {
                    hop,
                    service,
                    method,
                    status,
                    version,
                    timings,
                    ..
                } => {
                    let tls = timings
                        .tls_ms
                        .map(|m| format!(" tls={m:.1}ms"))
                        .unwrap_or_default();
                    let style = if *status < 400 {
                        t.success_style()
                    } else {
                        t.warning_style()
                    };
                    let text = format!(
                        "HTTP #{seq}.{hop} {method} {service} → {status} ({version}) total={:.1}ms dns={:.1}ms conn={:.1}ms{tls}",
                        timings.total_ms, timings.dns_ms, timings.connect_ms
                    );
                    lines.push(Line::styled(truncate_display(&text, width), style));
                }
                HttpDetail::Redirect {
                    hop,
                    from,
                    to,
                    followed,
                    reason,
                } => {
                    let text = format!(
                        "HTTP #{seq}.{hop} redirect ({}) {from} → {to} ({reason})",
                        if *followed { "followed" } else { "stopped" }
                    );
                    lines.push(Line::styled(truncate_display(&text, width), t.info_style()));
                }
                HttpDetail::Preview { hop, text, .. } => {
                    let line = format!("  body #{seq}.{hop}: {}", text.replace('\n', " "));
                    lines.push(Line::styled(truncate_display(&line, width), t.muted_style()));
                }
                HttpDetail::Failure {
                    hop,
                    phase,
                    message,
                } => {
                    let hop_s = hop.map(|h| format!(".{h}")).unwrap_or_default();
                    let text = format!("HTTP #{seq}{hop_s} FAIL ({phase}): {message}");
                    lines.push(Line::styled(truncate_display(&text, width), t.danger_style()));
                }
                HttpDetail::Headers { .. } => {}
            },
            Event::Resolution {
                seq,
                purpose,
                host,
                method,
                addresses,
                ..
            } => {
                let text = format!(
                    "Resolve #{seq} ({purpose}) {host} via {method} → {}",
                    addresses.join(", ")
                );
                lines.push(Line::styled(truncate_display(&text, width), t.muted_style()));
            }
            Event::Connection {
                seq,
                purpose,
                host,
                address,
                interface,
                ..
            } => {
                let addr = address.as_deref().unwrap_or("-");
                let iface = interface
                    .as_deref()
                    .map(|i| format!(" via {i}"))
                    .unwrap_or_default();
                let text = format!("Conn #{seq} ({purpose}) {host} → {addr}{iface}");
                lines.push(Line::styled(truncate_display(&text, width), t.muted_style()));
            }
            Event::PublicIp {
                seq,
                address,
                source,
                service,
            } => {
                let text = format!("PublicIP #{seq}: {address} ({source} @ {service})");
                lines.push(Line::styled(truncate_display(&text, width), t.accent_style()));
            }
            _ => {}
        }
    }
    for raw in &parsed.raw_lines {
        lines.push(Line::styled(truncate_display(raw, width), t.muted_style()));
    }
    lines
}

fn fmt_ms(ms: Option<f64>) -> String {
    match ms {
        Some(v) => format!("{v:.1}ms"),
        None => "-".into(),
    }
}

fn fmt_path_outcome(outcome: &PathOutcome) -> &'static str {
    match outcome {
        PathOutcome::Reply => "Reply",
        PathOutcome::TimeExceeded => "TimeExceeded",
        PathOutcome::Unreachable => "Unreachable",
        PathOutcome::NoResponse => "NoResponse",
        PathOutcome::PermissionDenied => "PermissionDenied",
        PathOutcome::Unavailable => "Unavailable",
        PathOutcome::PathChanged => "PathChanged",
        PathOutcome::TunLocal => "TunLocal",
        PathOutcome::Unconfirmed => "Unconfirmed",
    }
}

fn handle_diag_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    if app.routing.diag_focus == DiagFocus::Target {
        match key.code {
            KeyCode::Esc => {
                app.routing.diag_focus = DiagFocus::Results;
                if app.active_diag_op.is_some() {
                    cancel_active_diag(app);
                }
                return KeyOutcome::Handled;
            }
            KeyCode::Tab => {
                app.routing.diag_focus = next_diag_focus(app, app.routing.diag_focus, false);
                return KeyOutcome::Handled;
            }
            KeyCode::BackTab => {
                app.routing.diag_focus = next_diag_focus(app, app.routing.diag_focus, true);
                return KeyOutcome::Handled;
            }
            KeyCode::Enter => {
                dispatch_network_diagnostics(app);
                app.routing.diag_focus = DiagFocus::Results;
                return KeyOutcome::Handled;
            }
            _ => {
                app.routing.diag_target.0.key(key);
                return KeyOutcome::Handled;
            }
        }
    }

    match key.code {
        KeyCode::Char('v') => {
            switch_subview(app, SubView::Rules);
            KeyOutcome::Handled
        }
        KeyCode::Tab => {
            app.routing.diag_focus = next_diag_focus(app, app.routing.diag_focus, false);
            KeyOutcome::Handled
        }
        KeyCode::BackTab => {
            app.routing.diag_focus = next_diag_focus(app, app.routing.diag_focus, true);
            KeyOutcome::Handled
        }
        KeyCode::Char('f') => {
            app.routing.diag_focus = DiagFocus::Target;
            KeyOutcome::Handled
        }
        KeyCode::Char('p') => {
            let next = app.routing.diag_probe.next();
            select_diag_probe(app, next);
            KeyOutcome::Handled
        }
        KeyCode::Char('g') => {
            cycle_diag_egress(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('w') => {
            app.routing.diag_preset = app.routing.diag_preset.next();
            KeyOutcome::Handled
        }
        KeyCode::Char('y') => {
            app.routing.diag_family = app.routing.diag_family.next();
            KeyOutcome::Handled
        }
        KeyCode::Char('d') if app.routing.diag_probe == DiagProbeKind::Dns => {
            app.routing.diag_dns_record_idx =
                (app.routing.diag_dns_record_idx + 1) % DNS_RECORDS.len();
            KeyOutcome::Handled
        }
        KeyCode::Char('u') if app.routing.diag_probe == DiagProbeKind::Dns => {
            app.routing.diag_dns_server_idx =
                (app.routing.diag_dns_server_idx + 1) % DNS_SERVERS.len();
            KeyOutcome::Handled
        }
        KeyCode::Char('h') if app.routing.diag_probe == DiagProbeKind::Http => {
            app.routing.diag_http_head = !app.routing.diag_http_head;
            KeyOutcome::Handled
        }
        KeyCode::Char('r') | KeyCode::Char('R') => {
            refresh_diag_metadata(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('x') => {
            dispatch_network_diagnostics(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('c') | KeyCode::Esc => {
            cancel_active_diag(app);
            KeyOutcome::Handled
        }
        KeyCode::Enter | KeyCode::Char(' ') => match app.routing.diag_focus {
            DiagFocus::Probe => {
                let next = app.routing.diag_probe.next();
                select_diag_probe(app, next);
                KeyOutcome::Handled
            }
            DiagFocus::DnsRecord => {
                app.routing.diag_dns_record_idx =
                    (app.routing.diag_dns_record_idx + 1) % DNS_RECORDS.len();
                KeyOutcome::Handled
            }
            DiagFocus::DnsServer => {
                app.routing.diag_dns_server_idx =
                    (app.routing.diag_dns_server_idx + 1) % DNS_SERVERS.len();
                KeyOutcome::Handled
            }
            DiagFocus::HttpMethod => {
                app.routing.diag_http_head = !app.routing.diag_http_head;
                KeyOutcome::Handled
            }
            DiagFocus::Egress => {
                cycle_diag_egress(app);
                KeyOutcome::Handled
            }
            DiagFocus::Preset => {
                app.routing.diag_preset = app.routing.diag_preset.next();
                KeyOutcome::Handled
            }
            DiagFocus::Family => {
                app.routing.diag_family = app.routing.diag_family.next();
                KeyOutcome::Handled
            }
            DiagFocus::RunBtn => {
                if app.active_diag_op.is_some() {
                    cancel_active_diag(app);
                } else {
                    dispatch_network_diagnostics(app);
                }
                KeyOutcome::Handled
            }
            DiagFocus::Results | DiagFocus::Target => KeyOutcome::Ignored,
        },
        KeyCode::Up | KeyCode::Char('k') => {
            app.routing.diag_scroll = app.routing.diag_scroll.saturating_sub(1);
            KeyOutcome::Handled
        }
        KeyCode::Down | KeyCode::Char('j') => {
            let cap = app.routing.diag_max_scroll.0.load(Ordering::Relaxed);
            app.routing.diag_scroll = app.routing.diag_scroll.saturating_add(1).min(cap);
            KeyOutcome::Handled
        }
        KeyCode::PageUp => {
            app.routing.diag_scroll = app.routing.diag_scroll.saturating_sub(10);
            KeyOutcome::Handled
        }
        KeyCode::PageDown => {
            let cap = app.routing.diag_max_scroll.0.load(Ordering::Relaxed);
            app.routing.diag_scroll = app.routing.diag_scroll.saturating_add(10).min(cap);
            KeyOutcome::Handled
        }
        KeyCode::Home => {
            app.routing.diag_scroll = 0;
            KeyOutcome::Handled
        }
        _ => KeyOutcome::Ignored,
    }
}

fn next_diag_focus(app: &AppState, cur: DiagFocus, reverse: bool) -> DiagFocus {
    let mut order = vec![DiagFocus::Target, DiagFocus::Probe];
    match app.routing.diag_probe {
        DiagProbeKind::Dns => {
            order.push(DiagFocus::DnsRecord);
            order.push(DiagFocus::DnsServer);
        }
        DiagProbeKind::Http => {
            order.push(DiagFocus::HttpMethod);
        }
        _ => {}
    }
    order.extend([
        DiagFocus::Egress,
        DiagFocus::Preset,
        DiagFocus::Family,
        DiagFocus::RunBtn,
        DiagFocus::Results,
    ]);
    let idx = order.iter().position(|&f| f == cur).unwrap_or(0);
    let next = if reverse {
        (idx + order.len() - 1) % order.len()
    } else {
        (idx + 1) % order.len()
    };
    order[next]
}

fn select_diag_probe(app: &mut AppState, kind: DiagProbeKind) {
    let prev = app.routing.diag_probe;
    app.routing.diag_probe = kind;
    let cur_text = app.routing.diag_target.0.text.trim();
    if cur_text.is_empty() || cur_text == prev.default_target() {
        app.routing.diag_target = DiagTargetInput(TextInput::new(kind.default_target().into()));
    }
}

fn egress_options(app: &AppState) -> Vec<Egress> {
    let mut options = vec![Egress::System, Egress::Outbound("DIRECT".into())];
    let mut seen_ifaces = HashSet::new();
    if let Some(ns) = &app.network_state {
        for iface in &ns.interfaces {
            if !iface.name.trim().is_empty() && seen_ifaces.insert(iface.name.clone()) {
                options.push(Egress::Interface(iface.name.clone()));
            }
        }
    }
    let mut seen_out = HashSet::from(["DIRECT".to_owned()]);
    for tag in &app.node_tags {
        if !tag.trim().is_empty() && seen_out.insert(tag.clone()) {
            options.push(Egress::Outbound(tag.clone()));
        }
    }
    if let Some(snap) = app.snapshot() {
        for group in &snap.groups {
            if !group.name.trim().is_empty() && seen_out.insert(group.name.clone()) {
                options.push(Egress::Outbound(group.name.clone()));
            }
        }
    }
    options
}

fn cycle_diag_egress(app: &mut AppState) {
    let options = egress_options(app);
    let cur_idx = options
        .iter()
        .position(|e| e == &app.routing.diag_egress.0)
        .unwrap_or(0);
    let next = (cur_idx + 1) % options.len();
    app.routing.diag_egress.0 = options[next].clone();
}

fn dispatch_network_diagnostics(app: &mut AppState) {
    if app.active_diag_op.is_some() {
        app.set_toast(
            false,
            tr(
                app.lang,
                "诊断正在运行中，请先按 c 或 Esc 取消",
                "Diagnostic already running; press c or Esc to cancel",
            ),
        );
        return;
    }
    let instance = app
        .active_instance_name()
        .map(str::to_owned)
        .or_else(|| app.instances.first().map(|r| r.instance.name.clone()));
    let Some(instance) = instance else {
        app.set_toast(
            false,
            tr(
                app.lang,
                "请先创建或选择一个实例再运行诊断",
                "Create or select an instance before running diagnostics",
            ),
        );
        return;
    };

    let raw_target = app.routing.diag_target.0.text.trim();
    if raw_target.is_empty() {
        app.set_toast(
            false,
            tr(app.lang, "请输入诊断目标", "Diagnostic target is required"),
        );
        return;
    }

    let (count, interval_ms, timeout_ms, max_hops, probes_per_hop) =
        app.routing.diag_preset.params(app.routing.diag_probe);

    let probe = match app.routing.diag_probe {
        DiagProbeKind::Ping => Probe::Icmp {
            host: raw_target.to_owned(),
        },
        DiagProbeKind::Tcp => {
            let (host, port) = match parse_host_port(raw_target, 443) {
                Ok(pair) => pair,
                Err(msg) => {
                    app.set_toast(false, msg);
                    return;
                }
            };
            Probe::Tcp { host, port }
        }
        DiagProbeKind::Dns => {
            let (name, server) = match raw_target.split_once('@') {
                Some((n, s)) if !n.trim().is_empty() && !s.trim().is_empty() => {
                    (n.trim().to_owned(), s.trim().to_owned())
                }
                _ => (
                    raw_target.to_owned(),
                    DNS_SERVERS[app.routing.diag_dns_server_idx % DNS_SERVERS.len()].to_owned(),
                ),
            };
            let record =
                DNS_RECORDS[app.routing.diag_dns_record_idx % DNS_RECORDS.len()].to_owned();
            Probe::Dns {
                name,
                record,
                server,
            }
        }
        DiagProbeKind::Http => {
            let url = if raw_target.starts_with("http://") || raw_target.starts_with("https://") {
                raw_target.to_owned()
            } else {
                format!("https://{raw_target}")
            };
            let method = if app.routing.diag_http_head {
                "HEAD"
            } else {
                "GET"
            }
            .to_owned();
            Probe::Http { url, method }
        }
        DiagProbeKind::Trace => Probe::Trace {
            host: raw_target.to_owned(),
            max_hops,
            probes_per_hop,
        },
    };

    app.routing.diag_scroll = 0;
    app.send(UiCommand::NetworkDiagnostics {
        instance,
        request: NetworkDiagnosticsRequest {
            egress: app.routing.diag_egress.0.clone(),
            probe,
            count,
            interval_ms: interval_ms.to_string(),
            timeout_ms: timeout_ms.to_string(),
            resolver: None,
            family: app.routing.diag_family.to_model(),
        },
    });
}

fn cancel_active_diag(app: &mut AppState) {
    let Some(operation_id) = app.active_diag_op.clone() else {
        app.set_toast(
            false,
            tr(app.lang, "当前没有运行中的诊断任务", "No active diagnostic task"),
        );
        return;
    };
    app.send(UiCommand::CancelTask { operation_id });
}

fn sync_diag_cache(app: &AppState) {
    let mut cache = app.routing.diag_cache.lock().unwrap_or_else(|e| e.into_inner());
    match &app.diag_report {
        None => {
            if app.active_diag_op.as_deref() != cache.operation_id.as_deref()
                || cache.last_had_report
            {
                cache.operation_id = app.active_diag_op.clone();
                cache.items.clear();
                cache.seen_ids.clear();
                cache.last_had_report = false;
            }
        }
        Some(report) => {
            if cache.operation_id.as_deref() != Some(report.operation_id.as_str()) {
                cache.operation_id = Some(report.operation_id.clone());
                cache.items.clear();
                cache.seen_ids.clear();
            }
            cache.last_had_report = true;
            for item in &report.items {
                if cache.seen_ids.insert(item.id.clone()) {
                    cache.items.push(item.clone());
                }
            }
        }
    }
}

fn compute_scroll(selected: usize, prev_scroll: usize, view_rows: usize) -> usize {
    if view_rows == 0 {
        return 0;
    }
    if selected < prev_scroll {
        selected
    } else if selected >= prev_scroll + view_rows {
        selected + 1 - view_rows
    } else {
        prev_scroll
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::protocol::{Instance, InstanceDetails, Row};
    use crate::v2::action::{BackendEvent, DocKind, WorkspaceTab};
    use crate::v2::modals::ModalState;
    use crate::v2::shell;
    use astra_ipc::management::v2::{NetworkReport, NetworkResult, NetworkState};
    use astra_model::config::routing::RoutingConfig;
    use astra_model::control::RouteExplanation;
    use astra_model::nettool::{ProbeBinaryIdentity, SelectionHop};
    use astra_model::network_path::TraceSample;
    use astra_model::network_state::{Interface, InterfaceKind, Snapshot as NetStateSnapshot};
    use astra_model::network_tls::HttpTimings;
    use astra_model::runtime::{Group, RuntimeView, Snapshot as RuntimeSnapshot};
    use ratatui::{backend::TestBackend, Terminal};
    use std::{collections::HashMap, path::PathBuf};
    use tokio::sync::mpsc;

    fn test_app() -> (AppState, mpsc::Receiver<UiCommand>) {
        let (tx, mut rx) = mpsc::channel(256);
        let context = crate::windows::Context {
            executable: PathBuf::from("astra-tui"),
            home: PathBuf::from("state"),
            config: PathBuf::from("config"),
            bin: PathBuf::from("bin"),
            language: crate::i18n::Language::Simplified,
        };
        let mut app = AppState::new(
            PathBuf::from("management.sock"),
            context,
            crate::windows::Launch::default(),
            tx,
        );
        app.apply_backend_event(BackendEvent::InstancesUpdated {
            rows: vec![Row {
                instance: Instance {
                    name: "core".into(),
                    kind: CoreKind::Core,
                    config: PathBuf::from("core.toml"),
                },
                pid: Some(4242),
                state: "Running".into(),
                uptime: 300,
                changed: false,
            }],
            details: HashMap::from([("core".into(), InstanceDetails::default())]),
        });
        app.tab = WorkspaceTab::Routing;
        while rx.try_recv().is_ok() {}
        (app, rx)
    }

    const SAMPLE_ROUTING_TOML: &str = r#"# Top-level routing comment
default_action = "proxy:PROXY" # inline default comment
direct_local = true # keep LAN direct

# Rule 1 comment
[[rules]]
kind = "domain_suffix"
value = "google.com"
action = "proxy:PROXY" # google via proxy

# Rule 2 comment
[[rules]]
kind = "geoip"
value = "CN"
action = "direct"

[rule_sets.ads]
behavior = "domain"
format = "text"
payload = ["ads.example.com"]
"#;

    fn load_sample_doc(app: &mut AppState, text: &str) {
        app.apply_backend_event(BackendEvent::RoutingDocLoaded {
            instance: "core".into(),
            doc: Ok(LoadedDoc {
                instance: "core".into(),
                kind: DocKind::Routing,
                path: PathBuf::from("core.routing.toml"),
                text: text.to_owned(),
                original: text.to_owned(),
                revision: "rev-1".into(),
                writable: true,
            }),
        });
        sync_routing_doc(app);
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn toml_edit_roundtrip_reorder_add_edit_delete_preserves_comments() {
        let (mut app, mut rx) = test_app();
        load_sample_doc(&mut app, SAMPLE_ROUTING_TOML);

        // Toggle direct_local via Space
        assert_eq!(handle_key(&mut app, key(KeyCode::Char(' '))), KeyOutcome::Handled);
        // Move rule #0 down (J)
        app.routing.selected_rule = 0;
        assert_eq!(handle_key(&mut app, key(KeyCode::Char('J'))), KeyOutcome::Handled);
        assert_eq!(app.routing.selected_rule, 1);

        // Add rule via 3-step inline form: ip_cidr 10.0.0.0/8 direct
        assert_eq!(handle_key(&mut app, key(KeyCode::Char('a'))), KeyOutcome::Handled);
        assert!(captures_text_input(&app));
        // Move to ip_cidr (index 3)
        for _ in 0..3 {
            handle_key(&mut app, key(KeyCode::Right));
        }
        handle_key(&mut app, key(KeyCode::Enter));
        for ch in "10.0.0.0/8".chars() {
            handle_key(&mut app, key(KeyCode::Char(ch)));
        }
        handle_key(&mut app, key(KeyCode::Enter));
        // Clear default action input and type direct
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
        );
        for ch in "direct".chars() {
            handle_key(&mut app, key(KeyCode::Char(ch)));
        }
        handle_key(&mut app, key(KeyCode::Enter));
        assert!(!captures_text_input(&app));

        // Edit rule #0 (which is now CN/direct after move) -> change value to JP
        app.routing.selected_rule = 0;
        handle_key(&mut app, key(KeyCode::Char('e')));
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
        );
        for ch in "JP".chars() {
            handle_key(&mut app, key(KeyCode::Char(ch)));
        }
        handle_key(&mut app, key(KeyCode::Enter));
        handle_key(&mut app, key(KeyCode::Enter));

        // Save via Ctrl+S
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
        );
        let cmd = rx.try_recv().expect("expected SaveRouting command");
        let UiCommand::SaveRouting {
            instance,
            original,
            text,
        } = cmd
        else {
            panic!("expected SaveRouting, got {cmd:?}");
        };
        assert_eq!(instance, "core");
        assert_eq!(original, SAMPLE_ROUTING_TOML);

        // Verify comments & [rule_sets] preserved
        assert!(text.contains("# Top-level routing comment"));
        assert!(text.contains("# inline default comment"));
        assert!(text.contains("# keep LAN direct"));
        assert!(text.contains("# Rule 1 comment"));
        assert!(text.contains("# google via proxy"));
        assert!(text.contains("# Rule 2 comment"));
        assert!(text.contains("[rule_sets.ads]"));

        // Re-parse serialized TOML into RoutingConfig and verify new order & toggled direct_local
        let cfg: RoutingConfig = toml::from_str(&text).expect("valid RoutingConfig");
        assert!(!cfg.direct_local);
        assert_eq!(cfg.default_action, "proxy:PROXY");
        assert_eq!(cfg.rules.len(), 3);
        assert_eq!(cfg.rules[0].kind, "geoip");
        assert_eq!(cfg.rules[0].value, "JP");
        assert_eq!(cfg.rules[1].kind, "domain_suffix");
        assert_eq!(cfg.rules[1].value, "google.com");
        assert_eq!(cfg.rules[2].kind, "ip_cidr");
        assert_eq!(cfg.rules[2].value, "10.0.0.0/8");
        assert_eq!(cfg.rules[2].action, "direct");

        // Delete middle rule (index 1: google.com)
        app.routing.selected_rule = 1;
        handle_key(&mut app, key(KeyCode::Char('d')));
        let after_del = {
            app.routing
                .editor_cache
                .lock()
                .unwrap()
                .doc
                .as_ref()
                .unwrap()
                .to_string()
        };
        let cfg2: RoutingConfig = toml::from_str(&after_del).expect("valid after delete");
        assert_eq!(cfg2.rules.len(), 2);
        assert_eq!(cfg2.rules[0].value, "JP");
        assert_eq!(cfg2.rules[1].value, "10.0.0.0/8");
    }

    #[test]
    fn malformed_toml_never_panics_and_reports_inline_error() {
        let (mut app, mut rx) = test_app();
        load_sample_doc(&mut app, "default_action = [\n[[rules]]\nbroken ===");
        let err = app.routing.editor_cache.lock().unwrap_or_else(|e| e.into_inner()).parse_error.clone();
        assert!(err.is_some());

        // Attempting rule operations or save must not panic and must not send invalid SaveRouting
        handle_key(&mut app, key(KeyCode::Char('a')));
        handle_key(&mut app, key(KeyCode::Char('d')));
        handle_key(&mut app, key(KeyCode::Char('K')));
        handle_key(&mut app, key(KeyCode::Char(' ')));
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
        );
        assert!(rx.try_recv().is_err());

        // Opening TextEditorModal via Shift+E still works so user can repair raw TOML
        handle_key(&mut app, key(KeyCode::Char('E')));
        assert!(matches!(app.modal, Some(ModalState::TextEditor(_))));
    }

    #[test]
    fn rule_filter_and_delete_targets_real_rule_index() {
        let (mut app, _rx) = test_app();
        load_sample_doc(&mut app, SAMPLE_ROUTING_TOML);

        handle_key(&mut app, key(KeyCode::Char('/')));
        assert!(captures_text_input(&app));
        for ch in "CN".chars() {
            handle_key(&mut app, key(KeyCode::Char(ch)));
        }
        handle_key(&mut app, key(KeyCode::Enter));
        assert!(!captures_text_input(&app));

        let vis = visible_rules_snapshot(&app);
        assert_eq!(vis.len(), 1);
        assert_eq!(vis[0].0, 1);

        // Deleting while filtered removes real index 1 (CN), keeping google.com
        handle_key(&mut app, key(KeyCode::Char('d')));
        handle_key(&mut app, key(KeyCode::Esc));
        let remaining = visible_rules_snapshot(&app);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].1.value, "google.com");
    }

    #[test]
    fn route_simulator_emits_explain_route_and_captures_text_safely() {
        let (mut app, mut rx) = test_app();
        // Focus target via 'f'
        assert_eq!(
            shell::handle_key(&mut app, key(KeyCode::Char('f'))),
            KeyOutcome::Handled
        );
        assert!(captures_text_input(&app));

        // Typing global-reserved digits/letters ('1', 'm', 's', 't', 'l', 'q', '?') must NOT trigger shell globals!
        for ch in "1.1.1.1:53".chars() {
            assert_eq!(
                shell::handle_key(&mut app, key(KeyCode::Char(ch))),
                KeyOutcome::Handled
            );
        }
        assert_eq!(app.tab, WorkspaceTab::Routing);
        assert!(!app.should_quit);
        assert!(app.modal.is_none());

        // Tab -> SimNetwork (Space -> UDP) -> Tab -> SimInbound (Space -> HttpConnect -> Tun) -> Tab -> SimProcess
        shell::handle_key(&mut app, key(KeyCode::Tab));
        assert!(!captures_text_input(&app));
        handle_key(&mut app, key(KeyCode::Char(' ')));
        assert_eq!(app.routing.sim_network.0, Network::Udp);

        handle_key(&mut app, key(KeyCode::Tab));
        handle_key(&mut app, key(KeyCode::Char(' ')));
        handle_key(&mut app, key(KeyCode::Char(' ')));
        assert_eq!(app.routing.sim_inbound.0, Inbound::Tun);

        handle_key(&mut app, key(KeyCode::Tab));
        assert!(captures_text_input(&app));
        for ch in "curl".chars() {
            shell::handle_key(&mut app, key(KeyCode::Char(ch)));
        }

        // Pressing Enter on simulator emits ExplainRoute
        shell::handle_key(&mut app, key(KeyCode::Enter));
        let cmd = rx.try_recv().expect("expected ExplainRoute");
        let UiCommand::ExplainRoute { instance, request } = cmd else {
            panic!("expected ExplainRoute, got {cmd:?}");
        };
        assert_eq!(instance, "core");
        assert_eq!(request.target.host, "1.1.1.1");
        assert_eq!(request.target.port, 53);
        assert_eq!(request.destination_ip, Some("1.1.1.1".parse().unwrap()));
        assert_eq!(request.network, Network::Udp);
        assert_eq!(request.inbound, Inbound::Tun);
        assert_eq!(request.process.as_ref().map(|p| p.name.as_str()), Some("curl"));

        // Esc returns focus to RulesTable and releases text capture
        shell::handle_key(&mut app, key(KeyCode::Esc));
        assert!(!captures_text_input(&app));

        // Pressing 'x' from RulesTable also emits ExplainRoute
        shell::handle_key(&mut app, key(KeyCode::Char('x')));
        assert!(matches!(rx.try_recv(), Ok(UiCommand::ExplainRoute { .. })));
    }

    #[test]
    fn diagnostics_emits_network_diagnostics_and_cancel_task_and_accumulates_pages() {
        let (mut app, mut rx) = test_app();
        app.node_tags = vec!["HK-01".into(), "US-02".into()];
        app.network_state = Some(NetStateSnapshot {
            schema_version: 1,
            agent_id: "agent".into(),
            sampled_at_ms: "1".into(),
            dns_sampled_at_ms: "1".into(),
            interfaces: vec![Interface {
                id: "if1".into(),
                name: "eth0".into(),
                index: 1,
                kind: InterfaceKind::Physical,
                connected: true,
                addresses: vec![],
                source: "os".into(),
            }],
            dns: vec![],
            routes: vec![],
            issues: vec![],
            truncated: false,
        });

        // Toggle to Diagnostics via 'v'
        assert_eq!(
            shell::handle_key(&mut app, key(KeyCode::Char('v'))),
            KeyOutcome::Handled
        );
        assert_eq!(app.routing.sub_view, SubView::Diagnostics);
        assert!(!captures_text_input(&app));

        // Cycle Probe: Ping -> Tcp -> Dns -> Http -> Trace
        handle_key(&mut app, key(KeyCode::Char('p')));
        assert_eq!(app.routing.diag_probe, DiagProbeKind::Tcp);
        // Edit target while capturing
        handle_key(&mut app, key(KeyCode::Char('f')));
        assert!(captures_text_input(&app));
        for ch in "example.com:8443".chars() {
            shell::handle_key(&mut app, key(KeyCode::Char(ch)));
        }
        // Enter runs NetworkDiagnostics and moves focus to Results
        shell::handle_key(&mut app, key(KeyCode::Enter));
        assert!(!captures_text_input(&app));

        let cmd = rx.try_recv().expect("expected NetworkDiagnostics");
        let UiCommand::NetworkDiagnostics { instance, request } = cmd else {
            panic!("expected NetworkDiagnostics, got {cmd:?}");
        };
        assert_eq!(instance, "core");
        assert_eq!(
            request.probe,
            Probe::Tcp {
                host: "example.com".into(),
                port: 8443
            }
        );
        assert_eq!(request.egress, Egress::System);

        // Cycle egress to outbound:HK-01 and probe to Trace, verify timeout capped <= 1000ms
        handle_key(&mut app, key(KeyCode::Char('g'))); // DIRECT
        handle_key(&mut app, key(KeyCode::Char('g'))); // iface:eth0
        assert_eq!(app.routing.diag_egress.0, Egress::Interface("eth0".into()));
        handle_key(&mut app, key(KeyCode::Char('g'))); // outbound:HK-01
        assert_eq!(
            app.routing.diag_egress.0,
            Egress::Outbound("HK-01".into())
        );

        handle_key(&mut app, key(KeyCode::Char('p'))); // Dns
        handle_key(&mut app, key(KeyCode::Char('p'))); // Http
        handle_key(&mut app, key(KeyCode::Char('p'))); // Trace
        assert_eq!(app.routing.diag_probe, DiagProbeKind::Trace);
        handle_key(&mut app, key(KeyCode::Char('x')));
        let cmd2 = rx.try_recv().expect("expected Trace NetworkDiagnostics");
        let UiCommand::NetworkDiagnostics { request: req2, .. } = cmd2 else {
            panic!("expected NetworkDiagnostics");
        };
        assert!(matches!(req2.probe, Probe::Trace { .. }));
        assert!(req2.timeout_ms.parse::<u64>().unwrap() <= 1000);

        // Simulate DiagStarted + multi-page DiagReportUpdated + CancelTask
        app.apply_backend_event(BackendEvent::DiagStarted {
            operation_id: "op-99".into(),
            label: "Trace".into(),
        });
        let page1 = NetworkReport {
            operation_id: "op-99".into(),
            schema_version: 1,
            revision: "1".into(),
            state: NetworkState::Running,
            message: "Running".into(),
            started_ms: "100".into(),
            finished_ms: None,
            truncated: false,
            expired: false,
            items: vec![NetworkResult {
                id: "1".into(),
                sampled_at_ms: "101".into(),
                data: serde_json::to_value(Event::Trace {
                    seq: 1,
                    sample: TraceSample {
                        hop: 1,
                        probe: 1,
                        address: Some("192.168.1.1".into()),
                        rtt_ms: Some(1.5),
                        outcome: PathOutcome::TimeExceeded,
                        icmp_type: Some(11),
                        icmp_code: Some(0),
                        message: None,
                    },
                })
                .unwrap(),
            }],
            cursor: "1".into(),
            has_more: false,
        };
        app.apply_backend_event(BackendEvent::DiagReportUpdated(Box::new(page1)));
        sync_diag_cache(&app);
        assert_eq!(app.routing.diag_cache.lock().unwrap_or_else(|e| e.into_inner()).items.len(), 1);

        // Cancel via 'c'
        handle_key(&mut app, key(KeyCode::Char('c')));
        let cancel_cmd = rx.try_recv().expect("expected CancelTask");
        assert!(matches!(
            cancel_cmd,
            UiCommand::CancelTask { operation_id } if operation_id == "op-99"
        ));

        // Empty terminal page retains earlier item in diag_cache
        let page2 = NetworkReport {
            operation_id: "op-99".into(),
            schema_version: 1,
            revision: "2".into(),
            state: NetworkState::Cancelled,
            message: "Cancelled".into(),
            started_ms: "100".into(),
            finished_ms: Some("200".into()),
            truncated: false,
            expired: false,
            items: vec![],
            cursor: "1".into(),
            has_more: false,
        };
        app.apply_backend_event(BackendEvent::DiagReportUpdated(Box::new(page2)));
        sync_diag_cache(&app);
        assert_eq!(app.routing.diag_cache.lock().unwrap_or_else(|e| e.into_inner()).items.len(), 1);
    }

    #[test]
    fn renders_both_subviews_cleanly_at_80x24_and_140x40() {
        let (mut app, _rx) = test_app();
        load_sample_doc(&mut app, SAMPLE_ROUTING_TOML);
        let mut rv = RuntimeView::default();
        rv.snapshot = RuntimeSnapshot {
            pid: 4242,
            groups: vec![Group {
                name: "PROXY".into(),
                mode: "select".into(),
                selected: Some("HK-01".into()),
                testing: false,
                members: vec![],
            }],
            ..Default::default()
        };
        app.apply_backend_event(BackendEvent::RuntimeUpdated {
            instance: "core".into(),
            view: Box::new(rv),
        });
        app.apply_backend_event(BackendEvent::RouteExplained(Box::new(RouteExplanation {
            api_version: 1,
            pid: 4242,
            revision: 3,
            config: PathBuf::from("core.toml"),
            request: RouteRequest {
                destination_ip: None,
                target: Target {
                    host: "mail.google.com".into(),
                    port: 443,
                },
                network: Network::Tcp,
                inbound: Inbound::Socks5,
                process: None,
            },
            action: RouteAction::Proxy("PROXY".into()),
            path: "rule -> group:PROXY -> HK-01".into(),
            default_action: "proxy:PROXY".into(),
            condition: Some(("domain_suffix".into(), "google.com".into())),
        })));

        for (w, h) in [(80, 24), (140, 40), (48, 12), (0, 0)] {
            let backend = TestBackend::new(w, h);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| crate::v2::render_app(&app, frame))
                .unwrap();
        }

        // Open inline rule form and render at 80x24 & 140x40
        handle_key(&mut app, key(KeyCode::Char('a')));
        for (w, h) in [(80, 24), (140, 40)] {
            let backend = TestBackend::new(w, h);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| crate::v2::render_app(&app, frame))
                .unwrap();
        }
        handle_key(&mut app, key(KeyCode::Esc));

        // Switch to Diagnostics and populate rich Context + Http + Summary events
        handle_key(&mut app, key(KeyCode::Char('v')));
        let ctx_event = Event::Context(Box::new(DiagnosticContext {
            sampled_at_ms: "100".into(),
            running_core: None,
            config_digest: Some("abc".into()),
            config_observation: "matched_running".into(),
            actual_egress: Egress::Outbound("HK-01".into()),
            egress_source: "pinned_request".into(),
            config_used: true,
            selection_chain: vec![SelectionHop {
                group: "PROXY".into(),
                mode: "select".into(),
                selected: "HK-01".into(),
                source: "runtime".into(),
                interface: Some("eth0".into()),
            }],
            effective_interface: Some("eth0".into()),
            interface_source: Some("config".into()),
            probe_binary: ProbeBinaryIdentity {
                name: "astra-nettool".into(),
                version: "0.1.0".into(),
                compiled_at: "0".into(),
                target: "x86_64".into(),
                profile: "dev".into(),
                rustc: "1.91".into(),
                git_revision: None,
                capability_process_id: 10,
                executable: None,
                capabilities: vec![],
            },
        }));
        let http_event = Event::Http {
            seq: 1,
            detail: Box::new(HttpDetail::Response {
                hop: 1,
                service: "https://example.com".into(),
                method: "GET".into(),
                status: 200,
                version: "HTTP/1.1".into(),
                timings: HttpTimings {
                    connect_ms: 12.0,
                    dns_ms: 4.0,
                    transport_connect_ms: 8.0,
                    proxy_handshake_ms: None,
                    tls_ms: Some(15.0),
                    response_headers_ms: 20.0,
                    body_ms: 1.0,
                    total_ms: 48.0,
                },
                header_bytes: 200,
                preview_bytes: 50,
                body_truncated: false,
                headers_redacted: false,
                preview_redacted: false,
            }),
        };
        let sum_event = Event::Summary(Summary {
            sent: 1,
            received: 1,
            min_ms: Some(48.0),
            avg_ms: Some(48.0),
            max_ms: Some(48.0),
        });
        app.apply_backend_event(BackendEvent::DiagReportUpdated(Box::new(NetworkReport {
            operation_id: "op-render".into(),
            schema_version: 1,
            revision: "3".into(),
            state: NetworkState::Complete,
            message: "Completed".into(),
            started_ms: "100".into(),
            finished_ms: Some("150".into()),
            truncated: false,
            expired: false,
            items: vec![
                NetworkResult {
                    id: "1".into(),
                    sampled_at_ms: "101".into(),
                    data: serde_json::to_value(ctx_event).unwrap(),
                },
                NetworkResult {
                    id: "2".into(),
                    sampled_at_ms: "102".into(),
                    data: serde_json::to_value(http_event).unwrap(),
                },
                NetworkResult {
                    id: "3".into(),
                    sampled_at_ms: "103".into(),
                    data: serde_json::to_value(sum_event).unwrap(),
                },
            ],
            cursor: "3".into(),
            has_more: false,
        })));

        for (w, h) in [(80, 24), (140, 40), (48, 12)] {
            let backend = TestBackend::new(w, h);
            let mut terminal = Terminal::new(backend).unwrap();
            let completed = terminal
                .draw(|frame| crate::v2::render_app(&app, frame))
                .unwrap();
            if w >= 80 {
                let text = buffer_text(completed.buffer);
                assert!(text.contains("Ping"));
                assert!(text.contains("Tcp"));
                assert!(text.contains("Dns"));
                assert!(text.contains("Http"));
                assert!(text.contains("Trace"));
                assert!(text.contains("matched_running"));
                assert!(text.contains("HK-01"));
                assert!(text.contains("200"));
            }
        }
    }

    fn buffer_text(buf: &ratatui::buffer::Buffer) -> String {
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn renders_rules_buffer_content_and_unicode_inputs_safely() {
        let (mut app, mut rx) = test_app();
        load_sample_doc(&mut app, SAMPLE_ROUTING_TOML);
        app.apply_backend_event(BackendEvent::RouteExplained(Box::new(RouteExplanation {
            api_version: 1,
            pid: 4242,
            revision: 1,
            config: PathBuf::from("core.toml"),
            request: RouteRequest {
                destination_ip: None,
                target: Target {
                    host: "google.com".into(),
                    port: 443,
                },
                network: Network::Tcp,
                inbound: Inbound::Socks5,
                process: None,
            },
            action: RouteAction::Proxy("PROXY".into()),
            path: "rule -> PROXY".into(),
            default_action: "proxy:PROXY".into(),
            condition: Some(("domain_suffix".into(), "google.com".into())),
        })));

        for (w, h) in [(80, 24), (140, 40)] {
            let backend = TestBackend::new(w, h);
            let mut terminal = Terminal::new(backend).unwrap();
            let completed = terminal
                .draw(|frame| crate::v2::render_app(&app, frame))
                .unwrap();
            let text = buffer_text(completed.buffer);
            assert!(text.contains("direct_local:ON"));
            assert!(text.contains("default:proxy:PROXY"));
            assert!(text.contains("domain_suffix"));
            assert!(text.contains("google.com"));
            assert!(text.contains("PROXY"));
        }

        // Edit default_action inline via 'o' (reject bad action, then apply "direct")
        handle_key(&mut app, key(KeyCode::Char('o')));
        assert!(captures_text_input(&app));
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
        );
        for ch in "invalid_act".chars() {
            handle_key(&mut app, key(KeyCode::Char(ch)));
        }
        handle_key(&mut app, key(KeyCode::Enter));
        assert!(app.routing.default_action_input.as_ref().unwrap().1.is_some());
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
        );
        for ch in "direct".chars() {
            handle_key(&mut app, key(KeyCode::Char(ch)));
        }
        handle_key(&mut app, key(KeyCode::Enter));
        assert!(!captures_text_input(&app));

        // Alt+Up moves rule #1 up to #0
        app.routing.selected_rule = 1;
        handle_key(&mut app, KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
        assert_eq!(app.routing.selected_rule, 0);
        let vis = visible_rules_snapshot(&app);
        assert_eq!(vis[0].1.value, "CN");

        // Reload via 'r' emits LoadRoutingDoc
        handle_key(&mut app, key(KeyCode::Char('r')));
        assert!(matches!(rx.try_recv(), Ok(UiCommand::LoadRoutingDoc { .. })));

        // Type CJK characters in filter and simulator without UTF-8 panic
        handle_key(&mut app, key(KeyCode::Char('/')));
        for ch in "中文过滤测试".chars() {
            handle_key(&mut app, key(KeyCode::Char(ch)));
        }
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| crate::v2::render_app(&app, frame))
            .unwrap();
    }

    #[test]
    fn adding_first_rule_when_no_rules_table_exists_creates_valid_toml() {
        let (mut app, mut rx) = test_app();
        load_sample_doc(&mut app, "# minimal\ndefault_action = \"direct\"\n");

        // Open add rule form, pick ip_cidr, enter invalid CIDR first -> stays in step 2 with error
        handle_key(&mut app, key(KeyCode::Char('a')));
        for _ in 0..3 {
            handle_key(&mut app, key(KeyCode::Right));
        }
        handle_key(&mut app, key(KeyCode::Enter));
        for ch in "not-cidr".chars() {
            handle_key(&mut app, key(KeyCode::Char(ch)));
        }
        handle_key(&mut app, key(KeyCode::Enter));
        assert!(app.routing.rule_form.as_ref().unwrap().error.is_some());
        assert_eq!(
            app.routing.rule_form.as_ref().unwrap().step,
            RuleFormStep::Value
        );

        // Fix CIDR and finish
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
        );
        for ch in "10.0.0.0/8".chars() {
            handle_key(&mut app, key(KeyCode::Char(ch)));
        }
        handle_key(&mut app, key(KeyCode::Enter));
        handle_key(&mut app, key(KeyCode::Enter));
        assert!(app.routing.rule_form.is_none());

        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
        );
        let UiCommand::SaveRouting { text, .. } = rx.try_recv().unwrap() else {
            panic!("expected SaveRouting");
        };
        assert!(text.contains("# minimal"));
        let cfg: RoutingConfig = toml::from_str(&text).unwrap();
        assert_eq!(cfg.rules.len(), 1);
        assert_eq!(cfg.rules[0].kind, "ip_cidr");
        assert_eq!(cfg.rules[0].value, "10.0.0.0/8");
    }

    #[test]
    fn mouse_clicks_switch_subviews_and_select_rows() {
        let (mut app, _rx) = test_app();
        load_sample_doc(&mut app, SAMPLE_ROUTING_TOML);
        let body = Rect::new(0, 2, 120, 30);

        // Click "Diagnostics" pill in sub-view bar (y=2, near x=36)
        let diag_hb = compute_hitboxes(&app, body)
            .into_iter()
            .find(|h| h.target == HitTarget::SelectSubView(SubView::Diagnostics))
            .expect("diag subview hitbox");
        assert!(handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: diag_hb.rect.x,
                row: diag_hb.rect.y,
                modifiers: KeyModifiers::NONE,
            },
            body,
        ));
        assert_eq!(app.routing.sub_view, SubView::Diagnostics);

        // Click back to Rules
        let rules_hb = compute_hitboxes(&app, body)
            .into_iter()
            .find(|h| h.target == HitTarget::SelectSubView(SubView::Rules))
            .expect("rules subview hitbox");
        assert!(handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: rules_hb.rect.x,
                row: rules_hb.rect.y,
                modifiers: KeyModifiers::NONE,
            },
            body,
        ));
        assert_eq!(app.routing.sub_view, SubView::Rules);

        // Click second rule row
        let row1_hb = compute_hitboxes(&app, body)
            .into_iter()
            .find(|h| h.target == HitTarget::SelectRuleRow(1))
            .expect("row 1 hitbox");
        assert!(handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: row1_hb.rect.x,
                row: row1_hb.rect.y,
                modifiers: KeyModifiers::NONE,
            },
            body,
        ));
        assert_eq!(app.routing.selected_rule, 1);
    }
}
