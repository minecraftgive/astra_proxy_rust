//! Workspace 2: Traffic (live connections, freeze snapshot, inspector drawer, DNS & Fake-IP).
use crate::client::core_link::FakeIpLookupReply;
use crate::kit::TextInput;
use crate::v2::{
    action::{KeyOutcome, UiCommand},
    i18n::{tr, tr3, Lang},
    modals::{ConfirmAction, PromptTarget},
    state::AppState,
    theme::{display_width, format_bytes, format_duration, format_rate, truncate_display},
};
use astra_model::{
    network_state::InterfaceKind,
    runtime::{ChainPath, Connection, DnsQuery, DnsResolverStatus, DnsServer},
    CoreKind,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Cell, Paragraph, Row, Table, Wrap},
    Frame,
};
use std::{cmp::Reverse, collections::BTreeMap, fmt, net::IpAddr};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConnSort {
    #[default]
    BytesDesc,
    Newest,
    HostAsc,
}

impl ConnSort {
    pub fn next(self) -> Self {
        match self {
            Self::BytesDesc => Self::Newest,
            Self::Newest => Self::HostAsc,
            Self::HostAsc => Self::BytesDesc,
        }
    }

    pub fn label(self, lang: Lang) -> &'static str {
        match self {
            Self::BytesDesc => tr(lang, "流量 ↓", "Bytes ↓"),
            Self::Newest => tr(lang, "最新", "Newest"),
            Self::HostAsc => tr(lang, "主机 A-Z", "Host A-Z"),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct FrozenTraffic {
    pub instance: Option<String>,
    pub boot_id: Option<String>,
    pub active: usize,
    pub total: u64,
    pub truncated: bool,
    pub connections: Vec<Connection>,
    pub chains: BTreeMap<u64, ChainPath>,
    pub chain_previews: BTreeMap<String, ChainPath>,
    pub connection_generations: BTreeMap<u64, u64>,
    pub active_generation: Option<u64>,
    pub dns_records: Vec<DnsQuery>,
    pub dns_truncated: bool,
}

#[derive(Default)]
pub struct State {
    pub sub_tab: usize,
    pub selected_conn: usize,
    pub selected_conn_key: Option<(String, Option<String>, u64)>,
    pub selected_dns: usize,
    pub filter_focused: bool,
    pub sort: ConnSort,
    pub inspector_open: bool,
    pub conn_filter: TextInput,
    pub dns_filter: TextInput,
    pub frozen: Option<FrozenTraffic>,
    pub conn_scroll: usize,
    pub dns_scroll: usize,
}

impl fmt::Debug for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("State")
            .field("sub_tab", &self.sub_tab)
            .field("selected_conn", &self.selected_conn)
            .field("selected_conn_key", &self.selected_conn_key)
            .field("selected_dns", &self.selected_dns)
            .field("filter_focused", &self.filter_focused)
            .field("sort", &self.sort)
            .field("inspector_open", &self.inspector_open)
            .field("conn_filter", &self.conn_filter.text)
            .field("dns_filter", &self.dns_filter.text)
            .field("frozen", &self.frozen.is_some())
            .finish()
    }
}

const SHORTCUTS_FILTER_ZH: &[(&str, &str)] = &[("Enter/Esc", "完成筛选"), ("Ctrl+U", "清空")];
const SHORTCUTS_FILTER_EN: &[(&str, &str)] = &[("Enter/Esc", "Done"), ("Ctrl+U", "Clear")];

const SHORTCUTS_CONN_ZH: &[(&str, &str)] = &[
    ("v/Tab", "DNS"),
    ("/", "筛选"),
    ("Space", "冻结"),
    ("o", "排序"),
    ("Enter", "详情"),
    ("f", "Fake-IP"),
    ("d/D", "断开/全部"),
];
const SHORTCUTS_CONN_EN: &[(&str, &str)] = &[
    ("v/Tab", "DNS"),
    ("/", "Filter"),
    ("Space", "Freeze"),
    ("o", "Sort"),
    ("Enter", "Inspect"),
    ("f", "Fake-IP"),
    ("d/D", "Close/All"),
];

const SHORTCUTS_DNS_ZH: &[(&str, &str)] = &[
    ("v/Tab", "连接"),
    ("/", "筛选"),
    ("Space", "冻结"),
    ("Enter", "详情"),
    ("f", "Fake-IP"),
    ("R", "刷新"),
];
const SHORTCUTS_DNS_EN: &[(&str, &str)] = &[
    ("v/Tab", "Conns"),
    ("/", "Filter"),
    ("Space", "Freeze"),
    ("Enter", "Detail"),
    ("f", "Fake-IP"),
    ("R", "Refresh"),
];

pub fn captures_text_input(app: &AppState) -> bool {
    app.traffic.filter_focused
}

pub fn paste_text(app: &mut AppState, text: &str) {
    if !app.traffic.filter_focused {
        return;
    }
    let prev = active_filter(&app.traffic).text.clone();
    active_filter_mut(&mut app.traffic).insert(text);
    if active_filter(&app.traffic).text != prev {
        if is_dns_tab(&app.traffic) {
            app.traffic.selected_dns = 0;
            app.traffic.dns_scroll = 0;
        } else {
            app.traffic.selected_conn = 0;
            app.traffic.selected_conn_key = None;
            app.traffic.conn_scroll = 0;
        }
    }
}

pub fn shortcuts(app: &AppState) -> &'static [(&'static str, &'static str)] {
    if app.traffic.filter_focused {
        return match app.lang {
            Lang::En => SHORTCUTS_FILTER_EN,
            _ => SHORTCUTS_FILTER_ZH,
        };
    }
    if is_dns_tab(&app.traffic) {
        match app.lang {
            Lang::En => SHORTCUTS_DNS_EN,
            _ => SHORTCUTS_DNS_ZH,
        }
    } else {
        match app.lang {
            Lang::En => SHORTCUTS_CONN_EN,
            _ => SHORTCUTS_CONN_ZH,
        }
    }
}

fn is_dns_tab(state: &State) -> bool {
    state.sub_tab == 1
}

fn active_filter(state: &State) -> &TextInput {
    if is_dns_tab(state) {
        &state.dns_filter
    } else {
        &state.conn_filter
    }
}

fn active_filter_mut(state: &mut State) -> &mut TextInput {
    if is_dns_tab(state) {
        &mut state.dns_filter
    } else {
        &mut state.conn_filter
    }
}

fn active_frozen(app: &AppState) -> Option<&FrozenTraffic> {
    app.traffic
        .frozen
        .as_ref()
        .filter(|f| f.instance == app.active_instance)
}

fn current_conn_scope(app: &AppState, view: &ConnView<'_>) -> Option<(String, Option<String>)> {
    if view.is_frozen {
        let f = active_frozen(app)?;
        let inst = f.instance.clone()?;
        return Some((inst, f.boot_id.clone()));
    }
    let inst = app.active_instance.clone()?;
    let boot = app.active_boot_id().map(str::to_owned);
    Some((inst, boot))
}

fn resolve_conn_idx(app: &AppState, view: &ConnView<'_>) -> usize {
    if view.rows.is_empty() {
        return 0;
    }
    if let Some((ref key_inst, ref key_boot, key_id)) = app.traffic.selected_conn_key {
        if current_conn_scope(app, view).is_some_and(|(ci, cb)| ci == *key_inst && cb == *key_boot) {
            if let Some(pos) = view.rows.iter().position(|c| c.id == key_id) {
                return pos;
            }
        }
    }
    app.traffic
        .selected_conn
        .min(view.rows.len().saturating_sub(1))
}

fn pin_selected_conn(app: &mut AppState) {
    let resolved = {
        let view = build_conn_view(app);
        if view.rows.is_empty() {
            None
        } else {
            let idx = app
                .traffic
                .selected_conn
                .min(view.rows.len().saturating_sub(1));
            let key_id = view.rows[idx].id;
            let scope = current_conn_scope(app, &view);
            Some((idx, key_id, scope))
        }
    };
    let Some((idx, key_id, scope)) = resolved else {
        app.traffic.selected_conn = 0;
        return;
    };
    app.traffic.selected_conn = idx;
    if let Some((inst, boot)) = scope {
        app.traffic.selected_conn_key = Some((inst, boot, key_id));
    }
}

fn has_traffic_source(app: &AppState) -> bool {
    app.runtime.is_some() || active_frozen(app).is_some()
}

struct ConnView<'a> {
    active: usize,
    total: u64,
    truncated: bool,
    is_frozen: bool,
    active_generation: Option<u64>,
    ingress_paused: bool,
    rows: Vec<&'a Connection>,
    chains: Option<&'a BTreeMap<u64, ChainPath>>,
    previews: Option<&'a BTreeMap<String, ChainPath>>,
    generations: Option<&'a BTreeMap<u64, u64>>,
}

fn build_conn_view<'a>(app: &'a AppState) -> ConnView<'a> {
    let query = app.traffic.conn_filter.text.trim().to_ascii_lowercase();

    let (
        active,
        total,
        truncated,
        is_frozen,
        active_generation,
        ingress_paused,
        all_conns,
        chains,
        previews,
        generations,
    ) = if let Some(f) = active_frozen(app) {
        (
            f.active,
            f.total,
            f.truncated,
            true,
            f.active_generation,
            false,
            f.connections.as_slice(),
            Some(&f.chains),
            Some(&f.chain_previews),
            Some(&f.connection_generations),
        )
    } else if let Some(rv) = app.runtime.as_ref() {
        let tel = rv.telemetry.as_ref();
        (
            rv.snapshot.active,
            rv.snapshot.total,
            rv.snapshot.truncated,
            false,
            tel.and_then(|t| t.active_generation),
            tel.is_some_and(|t| t.ingress_paused),
            rv.snapshot.connections.as_slice(),
            tel.and_then(|t| t.chains.as_ref())
                .map(|c| &c.connections),
            tel.and_then(|t| t.chains.as_ref()).map(|c| &c.previews),
            tel.map(|t| &t.connection_generations),
        )
    } else {
        (0, 0, false, false, None, false, &[][..], None, None, None)
    };

    let mut rows: Vec<&'a Connection> = all_conns
        .iter()
        .filter(|c| connection_matches(c, &query, chains))
        .collect();

    match app.traffic.sort {
        ConnSort::BytesDesc => rows.sort_by_key(|c| {
            (
                Reverse(c.upload.saturating_add(c.download)),
                Reverse(c.id),
            )
        }),
        ConnSort::Newest => rows.sort_by_key(|c| (c.elapsed_ms, Reverse(c.id))),
        ConnSort::HostAsc => {
            rows.sort_by(|a, b| {
                a.host
                    .to_ascii_lowercase()
                    .cmp(&b.host.to_ascii_lowercase())
                    .then_with(|| a.port.cmp(&b.port))
                    .then_with(|| a.id.cmp(&b.id))
            });
        }
    }

    ConnView {
        active,
        total,
        truncated,
        is_frozen,
        active_generation,
        ingress_paused,
        rows,
        chains,
        previews,
        generations,
    }
}

fn connection_matches(
    conn: &Connection,
    query: &str,
    chains: Option<&BTreeMap<u64, ChainPath>>,
) -> bool {
    if query.is_empty() {
        return true;
    }
    if conn.host.to_ascii_lowercase().contains(query)
        || conn.port.to_string().contains(query)
        || conn.network.to_ascii_lowercase().contains(query)
        || conn.inbound.to_ascii_lowercase().contains(query)
        || conn.outbound.to_ascii_lowercase().contains(query)
        || conn.id.to_string().contains(query)
    {
        return true;
    }
    if conn
        .source
        .as_deref()
        .is_some_and(|s| s.to_ascii_lowercase().contains(query))
    {
        return true;
    }
    if let Some(path) = chains.and_then(|c| c.get(&conn.id)) {
        if path
            .hops
            .iter()
            .any(|h| h.name.to_ascii_lowercase().contains(query))
            || path
                .groups
                .iter()
                .any(|g| g.to_ascii_lowercase().contains(query))
        {
            return true;
        }
    }
    false
}

struct DnsView<'a> {
    is_frozen: bool,
    truncated: bool,
    total_records: usize,
    rows: Vec<&'a DnsQuery>,
    resolver: Option<&'a DnsResolverStatus>,
}

fn build_dns_view<'a>(app: &'a AppState) -> DnsView<'a> {
    let query = app.traffic.dns_filter.text.trim().to_ascii_lowercase();
    let resolver = app.telemetry().and_then(|t| t.dns_resolver.as_deref());

    let (is_frozen, truncated, all_records) = if let Some(f) = active_frozen(app) {
        (true, f.dns_truncated, f.dns_records.as_slice())
    } else if let Some(dns) = app.telemetry().and_then(|t| t.dns.as_deref()) {
        (false, dns.truncated, dns.records.as_slice())
    } else {
        (false, false, &[][..])
    };

    let rows: Vec<&'a DnsQuery> = all_records
        .iter()
        .filter(|q| dns_matches(q, &query))
        .collect();

    DnsView {
        is_frozen,
        truncated,
        total_records: all_records.len(),
        rows,
        resolver,
    }
}

fn dns_matches(q: &DnsQuery, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    q.domain.to_ascii_lowercase().contains(query)
        || q.query_type.to_ascii_lowercase().contains(query)
        || q.source.to_ascii_lowercase().contains(query)
        || q.status.to_ascii_lowercase().contains(query)
        || q.upstream
            .as_deref()
            .is_some_and(|u| u.to_ascii_lowercase().contains(query))
        || q.answers
            .iter()
            .any(|a| a.to_ascii_lowercase().contains(query))
        || q.error
            .as_deref()
            .is_some_and(|e| e.to_ascii_lowercase().contains(query))
}

fn format_target(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn parse_host_ip(host: &str) -> Option<IpAddr> {
    host.trim_matches(|c| c == '[' || c == ']').parse().ok()
}

fn outbound_chain_display<'a>(
    conn: &'a Connection,
    chains: Option<&'a BTreeMap<u64, ChainPath>>,
    previews: Option<&'a BTreeMap<String, ChainPath>>,
) -> (String, Option<&'a ChainPath>, bool) {
    if let Some(path) = chains.and_then(|c| c.get(&conn.id)) {
        let degraded = path.issue.is_some()
            || matches!(
                path.status.to_ascii_lowercase().as_str(),
                "broken" | "error" | "stale" | "degraded"
            );
        let text = if !path.hops.is_empty() {
            let hops: Vec<&str> = path.hops.iter().map(|h| h.name.as_str()).collect();
            if hops.len() == 1 && hops[0] == conn.outbound {
                conn.outbound.clone()
            } else {
                hops.join(" → ")
            }
        } else if !path.groups.is_empty() {
            format!("{} → {}", path.groups.join(" → "), conn.outbound)
        } else {
            conn.outbound.clone()
        };
        return (text, Some(path), degraded);
    }
    if let Some(preview) = previews.and_then(|p| p.get(&conn.outbound)) {
        if preview.hops.len() > 1 {
            let hops: Vec<&str> = preview.hops.iter().map(|h| h.name.as_str()).collect();
            return (hops.join(" → "), Some(preview), preview.issue.is_some());
        }
    }
    (conn.outbound.clone(), None, false)
}

fn egress_brief(app: &AppState) -> Option<String> {
    let tel_egress = app.telemetry().and_then(|t| t.egress.as_deref());
    let net_state = app.network_state.as_ref();

    let mut parts: Vec<String> = Vec::new();
    if let Some(eg) = tel_egress {
        let iface = eg
            .friendly_name
            .as_deref()
            .or(eg.interface.as_deref())
            .or(eg.configured_interface.as_deref());
        let gw = eg.gateway.as_deref().or(eg.gateway6.as_deref());
        match (iface, gw) {
            (Some(name), Some(g)) => parts.push(format!("{name} via {g}")),
            (Some(name), None) => parts.push(format!("{name} ({})", eg.mode)),
            (None, Some(g)) => parts.push(format!("{} via {g}", eg.mode)),
            (None, None) if !eg.mode.is_empty() => parts.push(eg.mode.clone()),
            _ => {}
        }
    } else if let Some(ns) = net_state {
        let primary = ns
            .interfaces
            .iter()
            .find(|i| i.connected && i.kind == InterfaceKind::Physical)
            .or_else(|| {
                ns.interfaces
                    .iter()
                    .find(|i| i.connected && i.kind != InterfaceKind::Loopback)
            })
            .or_else(|| ns.interfaces.iter().find(|i| i.connected));
        if let Some(iface) = primary {
            let addr = iface.addresses.first().map(|a| a.address.as_str());
            let gw = ns
                .routes
                .iter()
                .find(|r| {
                    (r.destination == "0.0.0.0/0"
                        || r.destination == "::/0"
                        || r.destination == "default")
                        && r.interface_id.as_deref().is_none_or(|id| id == iface.id)
                })
                .or_else(|| {
                    ns.routes.iter().find(|r| {
                        r.destination == "0.0.0.0/0"
                            || r.destination == "::/0"
                            || r.destination == "default"
                    })
                })
                .and_then(|r| r.gateway.as_deref());
            let mut label = iface.name.clone();
            if let Some(ip) = addr {
                label.push_str(&format!(" {ip}"));
            }
            if let Some(g) = gw {
                label.push_str(&format!(" via {g}"));
            }
            parts.push(label);
        } else if !ns.interfaces.is_empty() {
            parts.push(format!("{} ifaces", ns.interfaces.len()));
        }
    }

    if let Some(ns) = net_state {
        if !ns.issues.is_empty() {
            parts.push(format!("!{}", ns.issues.len()));
        }
    }

    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" · "))
    }
}

fn rect_contains(rect: Rect, col: u16, row: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

#[derive(Default, Clone, Copy)]
struct LayoutZones {
    conn_tab_rect: Rect,
    dns_tab_rect: Rect,
    filter_rect: Rect,
    freeze_rect: Rect,
    sort_rect: Option<Rect>,
    fake_ip_btn_rect: Option<Rect>,
    disconnect_btn_rect: Option<Rect>,
    disconnect_all_btn_rect: Option<Rect>,
    table_body_rect: Rect,
    drawer_close_rect: Option<Rect>,
    drawer_fake_ip_rect: Option<Rect>,
    drawer_disconnect_rect: Option<Rect>,
}

fn sub_tab_labels(app: &AppState, conn_count: usize, dns_count: usize, width: u16) -> (String, String) {
    let l = app.lang;
    let wide = width >= 106;
    let conn_label = match (l, wide) {
        (Lang::En, _) => format!(" Connections ({conn_count}) "),
        (Lang::ZhTw, true) => format!(" 活動連線 Connections ({conn_count}) "),
        (Lang::ZhTw, false) => format!(" 活動連線 ({conn_count}) "),
        (Lang::ZhCn, true) => format!(" 活动连接 Connections ({conn_count}) "),
        (Lang::ZhCn, false) => format!(" 活动连接 ({conn_count}) "),
    };
    let dns_label = match (l, wide) {
        (Lang::En, _) => format!(" DNS Queries ({dns_count}) "),
        (Lang::ZhTw, true) => format!(" DNS 查詢 DNS Queries ({dns_count}) "),
        (Lang::ZhTw, false) => format!(" DNS 查詢 ({dns_count}) "),
        (Lang::ZhCn, true) => format!(" DNS 查询 DNS Queries ({dns_count}) "),
        (Lang::ZhCn, false) => format!(" DNS 查询 ({dns_count}) "),
    };
    (conn_label, dns_label)
}

fn filter_chip_text(app: &AppState, max_cols: usize) -> String {
    let l = app.lang;
    let text = &active_filter(&app.traffic).text;
    let raw = if app.traffic.filter_focused {
        format!(" / {text}█ ")
    } else if text.is_empty() {
        format!(" / {} ", tr3(l, "筛选 (/)", "篩選 (/)", "Filter (/)"))
    } else {
        format!(" / {text} ")
    };
    truncate_display(&raw, max_cols.max(8))
}

fn drawer_action_labels(app: &AppState, is_ip: bool) -> (&'static str, String) {
    let l = app.lang;
    let fake_lbl = if is_ip { " [f] Fake-IP " } else { " [f] IP? " };
    let disc_lbl = format!(" [d] {} ", tr3(l, "断开", "斷開", "Disconnect"));
    (fake_lbl, disc_lbl)
}

fn compute_layout(app: &AppState, area: Rect) -> LayoutZones {
    let mut zones = LayoutZones::default();
    if area.width < 10 || area.height < 4 {
        return zones;
    }

    let conn_view = build_conn_view(app);
    let dns_view = build_dns_view(app);
    let conn_count = conn_view.active.max(conn_view.rows.len());
    let dns_count = dns_view.total_records;

    // Row 0: Sub-view bar
    let (conn_label, dns_label) = sub_tab_labels(app, conn_count, dns_count, area.width);
    let max_x = area.x.saturating_add(area.width);
    let mut x = area.x.saturating_add(1);
    let cw = (display_width(&conn_label) as u16).min(max_x.saturating_sub(x));
    zones.conn_tab_rect = Rect::new(x, area.y, cw, 1);
    x = x.saturating_add(cw).saturating_add(1);
    let dw = (display_width(&dns_label) as u16).min(max_x.saturating_sub(x));
    zones.dns_tab_rect = Rect::new(x, area.y, dw, 1);

    let mut cur_y = area.y.saturating_add(1);
    let bottom_y = area.y.saturating_add(area.height);

    // Optional DNS resolver header when on DNS tab and data source exists
    if is_dns_tab(&app.traffic) && has_traffic_source(app) && bottom_y.saturating_sub(cur_y) >= 6 {
        let resolver_h = if dns_view.resolver.is_some_and(|r| {
            !r.proxy_nameserver.is_empty() || !r.direct_nameserver.is_empty() || !r.fallback.is_empty()
        }) && bottom_y.saturating_sub(cur_y) >= 8
        {
            2
        } else {
            1
        };
        cur_y = cur_y.saturating_add(resolver_h);
    }

    // Toolbar row (if space remains)
    if cur_y < bottom_y {
        let l = app.lang;
        let mut tx = area.x.saturating_add(1);
        let filter_w_budget = (area.width / 4).clamp(14, 28) as usize;
        let filter_txt = filter_chip_text(app, filter_w_budget);
        let fw = (display_width(&filter_txt) as u16)
            .max(14)
            .min(max_x.saturating_sub(tx));
        zones.filter_rect = Rect::new(tx, cur_y, fw, 1);
        tx = tx.saturating_add(fw).saturating_add(1);

        let is_frozen = if is_dns_tab(&app.traffic) {
            dns_view.is_frozen
        } else {
            conn_view.is_frozen
        };
        let freeze_txt = if is_frozen {
            format!(" ⏸ {} ", tr3(l, "已冻结", "已凍結", "FROZEN"))
        } else {
            format!(" ● {} ", tr(l, "实时", "LIVE"))
        };
        let frw = (display_width(&freeze_txt) as u16).min(max_x.saturating_sub(tx));
        zones.freeze_rect = Rect::new(tx, cur_y, frw, 1);
        tx = tx.saturating_add(frw).saturating_add(1);

        if !is_dns_tab(&app.traffic) {
            let sort_txt = format!(" ↕ {} ", app.traffic.sort.label(l));
            let sw = (display_width(&sort_txt) as u16).min(max_x.saturating_sub(tx));
            if sw > 0 {
                zones.sort_rect = Some(Rect::new(tx, cur_y, sw, 1));
                tx = tx.saturating_add(sw).saturating_add(1);
            }

            let fake_txt = " f Fake-IP ";
            let fip_w = display_width(fake_txt) as u16;
            if tx.saturating_add(fip_w).saturating_add(16) <= max_x {
                zones.fake_ip_btn_rect = Some(Rect::new(tx, cur_y, fip_w, 1));
                tx = tx.saturating_add(fip_w).saturating_add(1);
            }

            let disc_txt = format!(" d {} ", tr3(l, "断开", "斷開", "Close"));
            let dw_btn = display_width(&disc_txt) as u16;
            if tx.saturating_add(dw_btn).saturating_add(16) <= max_x {
                zones.disconnect_btn_rect = Some(Rect::new(tx, cur_y, dw_btn, 1));
                tx = tx.saturating_add(dw_btn).saturating_add(1);
            }

            let dall_txt = format!(" D {} ", tr(l, "全断", "All"));
            let daw = display_width(&dall_txt) as u16;
            if tx.saturating_add(daw).saturating_add(14) <= max_x {
                zones.disconnect_all_btn_rect = Some(Rect::new(tx, cur_y, daw, 1));
            }
        } else {
            let fake_txt = format!(" f {} ", tr3(l, "Fake-IP 反查", "Fake-IP 反查", "Fake-IP Lookup"));
            let fip_w = (display_width(&fake_txt) as u16).min(max_x.saturating_sub(tx));
            if fip_w > 0 {
                zones.fake_ip_btn_rect = Some(Rect::new(tx, cur_y, fip_w, 1));
            }
        }
        cur_y = cur_y.saturating_add(1);
    }

    // Optional inline Fake-IP bar
    let show_inline_fake_ip = app.last_fake_ip.is_some()
        && has_traffic_source(app)
        && (is_dns_tab(&app.traffic) || !app.traffic.inspector_open)
        && bottom_y.saturating_sub(cur_y) >= 6;
    if show_inline_fake_ip {
        cur_y = cur_y.saturating_add(1);
    }

    let content_rect = Rect::new(
        area.x,
        cur_y,
        area.width,
        bottom_y.saturating_sub(cur_y),
    );
    if content_rect.height < 3 || !has_traffic_source(app) {
        return zones;
    }

    let (table_panel, drawer_panel) = split_content_and_drawer(app, content_rect);
    let table_inner = Rect::new(
        table_panel.x.saturating_add(1),
        table_panel.y.saturating_add(1),
        table_panel.width.saturating_sub(2),
        table_panel.height.saturating_sub(2),
    );
    if table_inner.height > 1 {
        zones.table_body_rect = Rect::new(
            table_inner.x,
            table_inner.y.saturating_add(1),
            table_inner.width,
            table_inner.height.saturating_sub(1),
        );
    }

    if let Some(dp) = drawer_panel {
        if dp.width >= 10 && dp.height >= 4 {
            let close_x = dp.x.saturating_add(dp.width).saturating_sub(5);
            zones.drawer_close_rect = Some(Rect::new(close_x, dp.y, 4, 1));
            let inner = Rect::new(
                dp.x.saturating_add(1),
                dp.y.saturating_add(1),
                dp.width.saturating_sub(2),
                dp.height.saturating_sub(2),
            );
            if inner.height >= 1 {
                let action_y = inner.y.saturating_add(inner.height.saturating_sub(1));
                let is_ip = if !is_dns_tab(&app.traffic) {
                    let sel = resolve_conn_idx(app, &conn_view);
                    conn_view
                        .rows
                        .get(sel)
                        .is_some_and(|c| parse_host_ip(&c.host).is_some())
                } else {
                    true
                };
                let (fake_lbl, disc_lbl) = drawer_action_labels(app, is_ip);
                let mut ax = inner.x;
                let f_w = (display_width(fake_lbl) as u16).min(inner.width);
                zones.drawer_fake_ip_rect = Some(Rect::new(ax, action_y, f_w, 1));
                ax = ax.saturating_add(f_w).saturating_add(1);
                if !is_dns_tab(&app.traffic) && ax < inner.x.saturating_add(inner.width) {
                    let d_w = (display_width(&disc_lbl) as u16)
                        .min(inner.x.saturating_add(inner.width).saturating_sub(ax));
                    zones.drawer_disconnect_rect = Some(Rect::new(ax, action_y, d_w, 1));
                }
            }
        }
    }

    zones
}

fn split_content_and_drawer(app: &AppState, content_rect: Rect) -> (Rect, Option<Rect>) {
    if !app.traffic.inspector_open {
        return (content_rect, None);
    }
    if !is_dns_tab(&app.traffic) && content_rect.width >= 110 && content_rect.height >= 7 {
        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(60), Constraint::Percentage(40)])
            .split(content_rect);
        return (chunks[0], Some(chunks[1]));
    }
    let drawer_h: u16 = if is_dns_tab(&app.traffic) {
        6
    } else if app.last_fake_ip.is_some() && content_rect.height >= 14 {
        9
    } else {
        8
    };
    if content_rect.height >= drawer_h.saturating_add(5) {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(5), Constraint::Length(drawer_h)])
            .split(content_rect);
        return (chunks[0], Some(chunks[1]));
    }
    if content_rect.height >= 8 {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(4), Constraint::Length(4)])
            .split(content_rect);
        return (chunks[0], Some(chunks[1]));
    }
    (content_rect, None)
}

pub fn render(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    if area.width < 10 || area.height < 4 {
        if area.width > 0 && area.height > 0 {
            let msg = truncate_display(
                tr(app.lang, "区域过小", "Area too small"),
                area.width as usize,
            );
            frame.render_widget(
                Paragraph::new(Line::styled(msg, app.theme.muted_style())),
                area,
            );
        }
        return;
    }

    let zones = compute_layout(app, area);
    let conn_view = build_conn_view(app);
    let dns_view = build_dns_view(app);
    let conn_count = conn_view.active.max(conn_view.rows.len());
    let dns_count = dns_view.total_records;

    // 1. Sub-view bar
    render_sub_view_bar(app, frame, area, &zones, conn_count, dns_count);

    let mut cur_y = area.y.saturating_add(1);
    let bottom_y = area.y.saturating_add(area.height);

    // 2. Optional DNS Resolver header (when on DNS tab)
    if is_dns_tab(&app.traffic) && has_traffic_source(app) && bottom_y.saturating_sub(cur_y) >= 6 {
        let used = render_dns_resolver_header(app, frame, Rect::new(area.x, cur_y, area.width, 2.min(bottom_y.saturating_sub(cur_y))), dns_view.resolver);
        cur_y = cur_y.saturating_add(used);
    }

    // 3. Toolbar
    if cur_y < bottom_y {
        render_toolbar(
            app,
            frame,
            Rect::new(area.x, cur_y, area.width, 1),
            &zones,
            &conn_view,
            &dns_view,
        );
        cur_y = cur_y.saturating_add(1);
    }

    // 4. Optional inline Fake-IP strip
    let show_inline_fake_ip = app.last_fake_ip.is_some()
        && has_traffic_source(app)
        && (is_dns_tab(&app.traffic) || !app.traffic.inspector_open)
        && bottom_y.saturating_sub(cur_y) >= 6;
    if show_inline_fake_ip {
        if let Some(reply) = app.last_fake_ip.as_ref() {
            render_fake_ip_strip(app, frame, Rect::new(area.x, cur_y, area.width, 1), reply);
        }
        cur_y = cur_y.saturating_add(1);
    }

    // 5. Main body
    let content_rect = Rect::new(
        area.x,
        cur_y,
        area.width,
        bottom_y.saturating_sub(cur_y),
    );
    if content_rect.height == 0 || content_rect.width == 0 {
        return;
    }

    if !has_traffic_source(app) {
        render_offline_state(app, frame, content_rect);
        return;
    }

    let (table_panel, drawer_panel) = split_content_and_drawer(app, content_rect);
    if is_dns_tab(&app.traffic) {
        render_dns_table(app, frame, table_panel, &dns_view);
        if let Some(dp) = drawer_panel {
            let sel = app
                .traffic
                .selected_dns
                .min(dns_view.rows.len().saturating_sub(1));
            render_dns_drawer(app, frame, dp, dns_view.rows.get(sel).copied());
        }
    } else {
        render_connections_table(app, frame, table_panel, &conn_view);
        if let Some(dp) = drawer_panel {
            let sel = resolve_conn_idx(app, &conn_view);
            render_connection_drawer(
                app,
                frame,
                dp,
                conn_view.rows.get(sel).copied(),
                &conn_view,
            );
        }
    }
}

fn render_sub_view_bar(
    app: &AppState,
    frame: &mut Frame<'_>,
    area: Rect,
    zones: &LayoutZones,
    conn_count: usize,
    dns_count: usize,
) {
    let t = &app.theme;
    let bar_rect = Rect::new(area.x, area.y, area.width, 1);
    frame.render_widget(Paragraph::new("").style(t.surface_style()), bar_rect);

    let (conn_label, dns_label) = sub_tab_labels(app, conn_count, dns_count, area.width);
    let is_dns = is_dns_tab(&app.traffic);

    let mut spans = vec![
        Span::styled(" ", t.surface_style()),
        Span::styled(
            truncate_display(&conn_label, zones.conn_tab_rect.width as usize),
            t.pill_style(!is_dns),
        ),
        Span::styled(" ", t.surface_style()),
        Span::styled(
            truncate_display(&dns_label, zones.dns_tab_rect.width as usize),
            t.pill_style(is_dns),
        ),
    ];

    let used_x = zones
        .dns_tab_rect
        .x
        .saturating_add(zones.dns_tab_rect.width);
    let max_x = area.x.saturating_add(area.width);
    let avail = max_x.saturating_sub(used_x) as usize;
    if avail >= 18 {
        let mut right_parts = Vec::new();
        if let Some(brief) = egress_brief(app) {
            right_parts.push(brief);
        }
        right_parts.push(format!(
            "↑{} ↓{}",
            format_rate(app.up_bps),
            format_rate(app.down_bps)
        ));
        let right_text = format!("{} ", right_parts.join(" · "));
        let clipped = truncate_display(&right_text, avail.saturating_sub(2));
        let cw = display_width(&clipped);
        let pad = avail.saturating_sub(cw);
        if pad > 0 {
            spans.push(Span::styled(" ".repeat(pad), t.surface_style()));
        }
        spans.push(Span::styled(clipped, t.muted_style()));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)).style(t.surface_style()), bar_rect);
}

fn format_dns_servers(label: &str, servers: &[DnsServer]) -> Option<String> {
    if servers.is_empty() {
        return None;
    }
    let items: Vec<String> = servers
        .iter()
        .take(3)
        .map(|s| {
            if s.transport.is_empty() {
                s.address.clone()
            } else {
                format!("{}:{}", s.transport, s.address)
            }
        })
        .collect();
    let suffix = if servers.len() > 3 {
        format!(" (+{})", servers.len() - 3)
    } else {
        String::new()
    };
    Some(format!("{label}: {}{suffix}", items.join(", ")))
}

fn render_dns_resolver_header(
    app: &AppState,
    frame: &mut Frame<'_>,
    area: Rect,
    resolver: Option<&DnsResolverStatus>,
) -> u16 {
    let t = &app.theme;
    let l = app.lang;
    let Some(res) = resolver else {
        let line = Line::from(vec![
            Span::styled(" ", t.bg_style()),
            Span::styled(
                truncate_display(
                    tr(l, "DNS 解析器遥测暂不可用", "DNS resolver telemetry unavailable"),
                    area.width.saturating_sub(2) as usize,
                ),
                t.muted_style(),
            ),
        ]);
        frame.render_widget(Paragraph::new(line).style(t.bg_style()), Rect::new(area.x, area.y, area.width, 1));
        return 1;
    };

    let status_pill = if res.enabled {
        Span::styled(
            format!(" DNS: {} ", tr(l, "启用", "ON")),
            t.badge_running(),
        )
    } else {
        Span::styled(
            format!(" DNS: {} ", tr(l, "停用", "OFF")),
            t.badge_stopped(),
        )
    };
    let mut row1 = vec![
        Span::styled(" ", t.bg_style()),
        status_pill,
        Span::raw(" "),
        Span::styled(
            format!(" Fake-IP:{} ", if res.fake_ip { "ON" } else { "OFF" }),
            t.pill_style(res.fake_ip),
        ),
        Span::raw(" "),
        Span::styled(
            format!(" IPv6:{} ", if res.ipv6 { "ON" } else { "OFF" }),
            t.pill_style(res.ipv6),
        ),
        Span::raw(" "),
        Span::styled(
            format!(
                " {}:{} ",
                tr3(l, "规则优先", "規則優先", "Rules"),
                if res.respect_rules { "ON" } else { "OFF" }
            ),
            t.pill_style(res.respect_rules),
        ),
        Span::raw(" "),
        Span::styled(
            format!(
                "{}: {}",
                tr(l, "策略", "Policies"),
                res.policy_count
            ),
            t.info_style(),
        ),
    ];
    if !res.listen.is_empty() && area.width >= 92 {
        let listen_s: Vec<String> = res.listen.iter().take(2).map(ToString::to_string).collect();
        row1.push(Span::styled(
            format!(" · {} {}", tr(l, "监听", "Listen"), listen_s.join(", ")),
            t.muted_style(),
        ));
    }

    let r1 = Rect::new(area.x, area.y, area.width, 1);
    frame.render_widget(Paragraph::new(Line::from(row1)).style(t.bg_style()), r1);

    let mut upstream_parts = Vec::new();
    if let Some(p) = format_dns_servers("Proxy", &res.proxy_nameserver) {
        upstream_parts.push(p);
    }
    if let Some(d) = format_dns_servers("Direct", &res.direct_nameserver) {
        upstream_parts.push(d);
    }
    if let Some(f) = format_dns_servers("Fallback", &res.fallback) {
        upstream_parts.push(f);
    }

    if area.height >= 2 && !upstream_parts.is_empty() {
        let r2 = Rect::new(area.x, area.y.saturating_add(1), area.width, 1);
        let text = truncate_display(
            &format!(" {}", upstream_parts.join("  |  ")),
            area.width as usize,
        );
        frame.render_widget(
            Paragraph::new(Line::styled(text, t.muted_style())).style(t.bg_style()),
            r2,
        );
        2
    } else {
        1
    }
}

fn render_toolbar(
    app: &AppState,
    frame: &mut Frame<'_>,
    area: Rect,
    zones: &LayoutZones,
    conn_view: &ConnView<'_>,
    dns_view: &DnsView<'_>,
) {
    let t = &app.theme;
    let l = app.lang;
    frame.render_widget(Paragraph::new("").style(t.bg_style()), area);

    let mut spans = vec![Span::styled(" ", t.bg_style())];

    // Filter pill
    let filter_txt = filter_chip_text(app, zones.filter_rect.width as usize);
    let filter_style = if app.traffic.filter_focused {
        t.pill_style(true)
    } else if !active_filter(&app.traffic).text.is_empty() {
        t.accent_style().bg(t.surface_alt)
    } else {
        t.surface_alt_style()
    };
    let padded_filter = if display_width(&filter_txt) < zones.filter_rect.width as usize {
        format!(
            "{filter_txt}{}",
            " ".repeat((zones.filter_rect.width as usize).saturating_sub(display_width(&filter_txt)))
        )
    } else {
        filter_txt
    };
    spans.push(Span::styled(padded_filter, filter_style));
    spans.push(Span::styled(" ", t.bg_style()));

    // Freeze / Live badge
    let is_frozen = if is_dns_tab(&app.traffic) {
        dns_view.is_frozen
    } else {
        conn_view.is_frozen
    };
    let (freeze_txt, freeze_style) = if is_frozen {
        (
            format!(" ⏸ {} ", tr3(l, "已冻结", "已凍結", "FROZEN")),
            if t.is_mono() {
                Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
            } else {
                Style::default()
                    .fg(t.bg)
                    .bg(t.warning)
                    .add_modifier(Modifier::BOLD)
            },
        )
    } else {
        (
            format!(" ● {} ", tr(l, "实时", "LIVE")),
            if t.is_mono() {
                t.success_style()
            } else {
                t.success_style().bg(t.surface_alt)
            },
        )
    };
    spans.push(Span::styled(
        truncate_display(&freeze_txt, zones.freeze_rect.width as usize),
        freeze_style,
    ));

    let mut used_w = 1usize
        + zones.filter_rect.width as usize
        + 1
        + zones.freeze_rect.width as usize;

    if !is_dns_tab(&app.traffic) {
        if let Some(sr) = zones.sort_rect {
            let sort_txt = format!(" ↕ {} ", app.traffic.sort.label(l));
            spans.push(Span::styled(" ", t.bg_style()));
            spans.push(Span::styled(
                truncate_display(&sort_txt, sr.width as usize),
                t.surface_alt_style(),
            ));
            used_w += 1 + sr.width as usize;
        }
        if let Some(fr) = zones.fake_ip_btn_rect {
            spans.push(Span::styled(" ", t.bg_style()));
            spans.push(Span::styled(
                truncate_display(" f Fake-IP ", fr.width as usize),
                t.surface_alt_style(),
            ));
            used_w += 1 + fr.width as usize;
        }
        if let Some(dr) = zones.disconnect_btn_rect {
            let disc_txt = format!(" d {} ", tr3(l, "断开", "斷開", "Close"));
            spans.push(Span::styled(" ", t.bg_style()));
            spans.push(Span::styled(
                truncate_display(&disc_txt, dr.width as usize),
                t.surface_alt_style(),
            ));
            used_w += 1 + dr.width as usize;
        }
        if let Some(dar) = zones.disconnect_all_btn_rect {
            let dall_txt = format!(" D {} ", tr(l, "全断", "All"));
            spans.push(Span::styled(" ", t.bg_style()));
            spans.push(Span::styled(
                truncate_display(&dall_txt, dar.width as usize),
                t.danger_style().bg(t.surface_alt),
            ));
            used_w += 1 + dar.width as usize;
        }
    } else if let Some(fr) = zones.fake_ip_btn_rect {
        let fake_txt = format!(" f {} ", tr3(l, "Fake-IP 反查", "Fake-IP 反查", "Fake-IP Lookup"));
        spans.push(Span::styled(" ", t.bg_style()));
        spans.push(Span::styled(
            truncate_display(&fake_txt, fr.width as usize),
            t.surface_alt_style(),
        ));
        used_w += 1 + fr.width as usize;
    }

    // Right-aligned counts & truncated / ingress_paused badges
    let avail = (area.width as usize).saturating_sub(used_w);
    if avail >= 6 {
        let mut badges = Vec::new();
        if !is_dns_tab(&app.traffic) {
            if conn_view.ingress_paused {
                badges.push((
                    format!("[{}]", tr3(l, "入口暂停", "入口暫停", "PAUSED")),
                    t.warning_style(),
                ));
            }
            if conn_view.truncated {
                badges.push((
                    format!("[{}]", tr(l, "截断", "TRUNC")),
                    t.warning_style(),
                ));
            }
            let counts = if app.traffic.conn_filter.text.trim().is_empty() {
                format!(
                    "{}:{} · {}:{}",
                    tr(l, "活动", "Active"),
                    conn_view.active,
                    tr(l, "累计", "Total"),
                    conn_view.total
                )
            } else {
                format!(
                    "{}/{} · {}:{}",
                    conn_view.rows.len(),
                    conn_view.active,
                    tr(l, "累计", "Total"),
                    conn_view.total
                )
            };
            badges.push((counts, t.muted_style()));
        } else {
            if dns_view.truncated {
                badges.push((
                    format!("[{}]", tr(l, "截断", "TRUNC")),
                    t.warning_style(),
                ));
            }
            let counts = if app.traffic.dns_filter.text.trim().is_empty() {
                format!("{}:{}", tr3(l, "记录", "記錄", "Records"), dns_view.total_records)
            } else {
                format!("{}/{}", dns_view.rows.len(), dns_view.total_records)
            };
            badges.push((counts, t.muted_style()));
        }

        let combined_len: usize = badges
            .iter()
            .map(|(s, _)| display_width(s))
            .sum::<usize>()
            + badges.len().saturating_sub(1)
            + 1;
        if avail >= combined_len {
            let pad = avail.saturating_sub(combined_len);
            if pad > 0 {
                spans.push(Span::styled(" ".repeat(pad), t.bg_style()));
            }
            for (idx, (txt, st)) in badges.into_iter().enumerate() {
                if idx > 0 {
                    spans.push(Span::styled(" ", t.bg_style()));
                }
                spans.push(Span::styled(txt, st));
            }
            spans.push(Span::styled(" ", t.bg_style()));
        } else if let Some((last_txt, last_st)) = badges.pop() {
            let clipped = truncate_display(&last_txt, avail.saturating_sub(2));
            let cw = display_width(&clipped);
            let pad = avail.saturating_sub(cw + 1);
            if pad > 0 {
                spans.push(Span::styled(" ".repeat(pad), t.bg_style()));
            }
            spans.push(Span::styled(clipped, last_st));
            spans.push(Span::styled(" ", t.bg_style()));
        }
    }

    frame.render_widget(Paragraph::new(Line::from(spans)).style(t.bg_style()), area);
}

fn fake_ip_summary_spans(app: &AppState, reply: &FakeIpLookupReply) -> Vec<Span<'static>> {
    let t = &app.theme;
    let l = app.lang;
    let mut spans = vec![
        Span::styled(" Fake-IP ", t.pill_style(true)),
        Span::styled(format!(" [{}] ", reply.instance), t.muted_style()),
    ];
    if reply.mappings.is_empty() {
        let msg = reply
            .message
            .as_deref()
            .unwrap_or_else(|| tr(l, "无映射记录", "No mappings"));
        spans.push(Span::styled(msg.to_owned(), t.warning_style()));
        return spans;
    }
    for (idx, m) in reply.mappings.iter().enumerate() {
        if idx > 0 {
            spans.push(Span::styled("  ·  ", t.muted_style()));
        }
        spans.push(Span::styled(m.address.clone(), t.info_style()));
        spans.push(Span::styled(" → ", t.muted_style()));
        match &m.domain {
            Some(dom) => spans.push(Span::styled(dom.clone(), t.success_style())),
            None => spans.push(Span::styled(
                tr(l, "未映射", "Not mapped").to_owned(),
                t.warning_style(),
            )),
        }
    }
    if let Some(msg) = &reply.message {
        spans.push(Span::styled(format!(" ({msg})"), t.muted_style()));
    }
    spans
}

fn render_fake_ip_strip(
    app: &AppState,
    frame: &mut Frame<'_>,
    area: Rect,
    reply: &FakeIpLookupReply,
) {
    let t = &app.theme;
    let spans = fake_ip_summary_spans(app, reply);
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(t.surface_alt_style()),
        area,
    );
}

fn render_offline_state(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    let t = &app.theme;
    let l = app.lang;
    let title = if is_dns_tab(&app.traffic) {
        tr3(l, " DNS 查询观测 ", " DNS 查詢觀測 ", " DNS Queries ")
    } else {
        tr3(l, " 活动连接观测 ", " 活動連線觀測 ", " Live Connections ")
    };
    let block = t.panel_block(title, true);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let mut lines: Vec<Line<'static>> = Vec::new();
    if app.active_kind() == Some(CoreKind::Server) {
        lines.push(Line::styled(
            tr3(
                l,
                "当前实例为 Server 模式，不采集代理连接与 DNS 查询流水。",
                "目前實例為 Server 模式，不採集代理連線與 DNS 查詢紀錄。",
                "Active instance is Server kind; proxy connection and DNS telemetry apply to Core instances.",
            ),
            t.text_style(),
        ));
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            tr3(
                l,
                "按 1 前往控制台，或按 4 切换到配置档切换 Core 实例。",
                "按 1 前往控制台，或按 4 切換到設定檔切換 Core 實例。",
                "Press 1 for Control or 4 for Profiles to switch to a Core instance.",
            ),
            t.muted_style(),
        ));
    } else if app.is_running() {
        lines.push(Line::from(vec![
            Span::styled(format!("{} ", app.spinner_char()), t.accent_style()),
            Span::styled(
                tr3(
                    l,
                    "正在等待核心返回实时流量遥测快照...",
                    "正在等待核心回傳即時流量遙測快照...",
                    "Waiting for live runtime telemetry snapshot from Core...",
                ),
                t.text_style(),
            ),
        ]));
    } else {
        lines.push(Line::styled(
            tr3(
                l,
                "核心未运行，暂无实时连接与 DNS 观测数据。",
                "核心未執行，暫無即時連線與 DNS 觀測資料。",
                "Core is stopped; live connections and DNS telemetry are unavailable.",
            ),
            t.text_style(),
        ));
        if let Some(err) = &app.core_error {
            lines.push(Line::styled(
                format!("{}: {err}", tr(l, "状态", "Reason")),
                t.warning_style(),
            ));
        }
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            tr3(
                l,
                "按 1 前往控制台启动核心，或按 R 刷新操作系统网络状态。",
                "按 1 前往控制台啟動核心，或按 R 重新整理作業系統網路狀態。",
                "Press 1 for Control to start Core, or R to refresh OS network state.",
            ),
            t.muted_style(),
        ));
    }

    if let Some(ns) = &app.network_state {
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            tr3(
                l,
                "操作系统网络接口摘要",
                "作業系統網路介面摘要",
                "OS Network Interface Summary",
            ),
            t.accent_style(),
        ));
        for iface in ns.interfaces.iter().take(4) {
            let dot = if iface.connected { "●" } else { "○" };
            let addrs: Vec<&str> = iface.addresses.iter().map(|a| a.address.as_str()).collect();
            let addr_text = if addrs.is_empty() {
                "-".to_owned()
            } else {
                addrs.join(", ")
            };
            let st = if iface.connected {
                t.success_style()
            } else {
                t.muted_style()
            };
            lines.push(Line::from(vec![
                Span::styled(format!("  {dot} {} ", iface.name), st),
                Span::styled(format!("({:?}) ", iface.kind), t.muted_style()),
                Span::styled(addr_text, t.text_style()),
            ]));
        }
        if !ns.issues.is_empty() {
            lines.push(Line::styled(
                format!(
                    "  ! {}: {}",
                    tr3(l, "网络告警", "網路告警", "Issues"),
                    ns.issues
                        .iter()
                        .map(|i| format!("{}: {}", i.component, i.message))
                        .collect::<Vec<_>>()
                        .join("; ")
                ),
                t.warning_style(),
            ));
        }
    }

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}

fn adjust_scroll(saved_scroll: usize, selected: usize, total: usize, view_rows: usize) -> usize {
    if total == 0 || view_rows == 0 {
        return 0;
    }
    let mut scroll = saved_scroll.min(total.saturating_sub(1));
    if selected < scroll {
        scroll = selected;
    } else if selected >= scroll + view_rows {
        scroll = selected + 1 - view_rows;
    }
    scroll
}

fn outbound_style(app: &AppState, outbound: &str, degraded: bool) -> Style {
    let t = &app.theme;
    if degraded {
        return t.warning_style();
    }
    let lower = outbound.to_ascii_lowercase();
    if lower == "direct" {
        t.success_style()
    } else if lower == "reject" || lower == "block" {
        t.danger_style()
    } else {
        t.accent_style()
    }
}

fn render_connections_table(
    app: &AppState,
    frame: &mut Frame<'_>,
    area: Rect,
    view: &ConnView<'_>,
) {
    let t = &app.theme;
    let l = app.lang;
    let title = if view.is_frozen {
        format!(
            " {} ({}) [{}] ",
            tr3(l, "活动连接", "活動連線", "Connections"),
            view.rows.len(),
            tr3(l, "冻结", "凍結", "FROZEN")
        )
    } else {
        format!(
            " {} ({}) ",
            tr3(l, "活动连接", "活動連線", "Connections"),
            view.rows.len()
        )
    };
    let block = t.panel_block(title, !app.traffic.filter_focused);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width < 12 || inner.height < 2 {
        return;
    }

    if view.rows.is_empty() {
        let query = app.traffic.conn_filter.text.trim();
        let msg = if query.is_empty() {
            tr3(
                l,
                "当前无活动连接 (实时采样中)",
                "目前無活動連線 (即時採樣中)",
                "No active connections",
            )
            .to_owned()
        } else {
            format!(
                "{}: \"{query}\" (Esc {})",
                tr3(l, "无匹配连接", "無符合連線", "No connections matching"),
                tr(l, "清空", "clear")
            )
        };
        frame.render_widget(
            Paragraph::new(Line::styled(format!(" {msg}"), t.muted_style()))
                .wrap(Wrap { trim: true }),
            inner,
        );
        return;
    }

    let compact = inner.width < 72;
    let data_rows = inner.height.saturating_sub(1) as usize;
    let sel = resolve_conn_idx(app, &view);
    let scroll = adjust_scroll(app.traffic.conn_scroll, sel, view.rows.len(), data_rows);

    let header = if compact {
        Row::new(vec![
            Cell::from(tr3(l, "目标", "目標", "Target")),
            Cell::from(tr(l, "出站", "Outbound")),
            Cell::from("↑"),
            Cell::from("↓"),
            Cell::from(tr3(l, "时长", "時長", "Dur")),
        ])
    } else {
        Row::new(vec![
            Cell::from(tr3(l, "目标", "目標", "Target")),
            Cell::from(tr3(l, "来源", "來源", "Source")),
            Cell::from(tr3(l, "协议/入站", "協定/入站", "Proto/In")),
            Cell::from(tr3(l, "出站链路", "出站鏈路", "Outbound/Chain")),
            Cell::from(format!("↑ {}", tr(l, "上传", "Up"))),
            Cell::from(format!("↓ {}", tr(l, "下载", "Down"))),
            Cell::from(tr3(l, "时长", "時長", "Dur")),
        ])
    }
    .style(t.muted_style().add_modifier(Modifier::BOLD));

    let narrow = inner.width < 98;
    let target_budget = if compact {
        (inner.width as usize).saturating_sub(28).max(14)
    } else if narrow {
        (inner.width as usize).saturating_sub(44) * 9 / 17
    } else {
        (inner.width as usize / 3).max(18)
    };
    let chain_budget = if compact {
        16
    } else if narrow {
        (inner.width as usize).saturating_sub(44) * 8 / 17
    } else {
        (inner.width as usize / 4).max(16)
    };

    let rows: Vec<Row<'_>> = view
        .rows
        .iter()
        .enumerate()
        .skip(scroll)
        .take(data_rows)
        .map(|(idx, conn)| {
            let is_sel = idx == sel;
            let row_style = if is_sel {
                t.selection_style()
            } else {
                t.text_style()
            };
            let target = truncate_display(&format_target(&conn.host, conn.port), target_budget);
            let (chain_text, _, degraded) =
                outbound_chain_display(conn, view.chains, view.previews);
            let chain_cell = truncate_display(
                &if degraded {
                    format!("! {chain_text}")
                } else {
                    chain_text
                },
                chain_budget,
            );
            let up = format_bytes(conn.upload);
            let down = format_bytes(conn.download);
            let dur = format_duration(conn.elapsed_ms / 1000);
            let out_st = if is_sel {
                row_style
            } else {
                outbound_style(app, &conn.outbound, degraded)
            };

            if compact {
                Row::new(vec![
                    Cell::from(Span::styled(target, row_style)),
                    Cell::from(Span::styled(chain_cell, out_st)),
                    Cell::from(Span::styled(up, row_style)),
                    Cell::from(Span::styled(down, row_style)),
                    Cell::from(Span::styled(dur, row_style)),
                ])
                .style(row_style)
            } else {
                let source = truncate_display(conn.source.as_deref().unwrap_or("-"), 14);
                let proto = truncate_display(&format!("{}·{}", conn.network, conn.inbound), 13);
                Row::new(vec![
                    Cell::from(Span::styled(target, row_style)),
                    Cell::from(Span::styled(
                        source,
                        if is_sel { row_style } else { t.muted_style() },
                    )),
                    Cell::from(Span::styled(
                        proto,
                        if is_sel { row_style } else { t.info_style() },
                    )),
                    Cell::from(Span::styled(chain_cell, out_st)),
                    Cell::from(Span::styled(up, row_style)),
                    Cell::from(Span::styled(down, row_style)),
                    Cell::from(Span::styled(
                        dur,
                        if is_sel { row_style } else { t.muted_style() },
                    )),
                ])
                .style(row_style)
            }
        })
        .collect();

    let widths = if compact {
        vec![
            Constraint::Fill(3),
            Constraint::Fill(2),
            Constraint::Length(8),
            Constraint::Length(8),
            Constraint::Length(6),
        ]
    } else if narrow {
        vec![
            Constraint::Fill(9),
            Constraint::Length(7),
            Constraint::Length(9),
            Constraint::Fill(8),
            Constraint::Length(8),
            Constraint::Length(8),
            Constraint::Length(6),
        ]
    } else {
        vec![
            Constraint::Fill(3),
            Constraint::Length(12),
            Constraint::Length(12),
            Constraint::Fill(2),
            Constraint::Length(9),
            Constraint::Length(9),
            Constraint::Length(7),
        ]
    };

    let table = Table::new(rows, widths).header(header).column_spacing(1);
    frame.render_widget(table, inner);
}

fn render_connection_drawer(
    app: &AppState,
    frame: &mut Frame<'_>,
    area: Rect,
    conn: Option<&Connection>,
    view: &ConnView<'_>,
) {
    let t = &app.theme;
    let l = app.lang;

    let title = match conn {
        Some(c) => {
            let gen_part = view
                .generations
                .and_then(|g| g.get(&c.id))
                .map(|g| format!(" gen {g}"))
                .unwrap_or_default();
            format!(
                " {} #{}{} ",
                tr3(l, "连接详情", "連線詳情", "Connection"),
                c.id,
                gen_part
            )
        }
        None => format!(" {} ", tr3(l, "连接详情", "連線詳情", "Connection Inspector")),
    };
    let block = t.panel_block(title, true);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    // Render [×] close button on top right border row
    if area.width >= 10 {
        let close_x = area.x.saturating_add(area.width).saturating_sub(5);
        frame.render_widget(
            Paragraph::new(Line::styled(" × ", t.muted_style())),
            Rect::new(close_x, area.y, 4, 1),
        );
    }

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let Some(c) = conn else {
        frame.render_widget(
            Paragraph::new(Line::styled(
                tr3(l, "未选中任何连接", "未選取任何連線", "No connection selected"),
                t.muted_style(),
            )),
            inner,
        );
        return;
    };

    let target = format_target(&c.host, c.port);
    let is_ip = parse_host_ip(&c.host).is_some();
    let gen_str = match view.generations.and_then(|g| g.get(&c.id)) {
        Some(g) => {
            if Some(*g) == view.active_generation {
                format!("#{g} ({})", tr(l, "当前代", "active"))
            } else {
                format!("#{g} ({})", tr3(l, "旧代", "舊代", "prior"))
            }
        }
        None => "-".to_owned(),
    };

    let (chain_summary, chain_path, degraded) =
        outbound_chain_display(c, view.chains, view.previews);
    let chain_detail = if let Some(path) = chain_path {
        let hops = if path.hops.is_empty() {
            chain_summary.clone()
        } else {
            path.hops
                .iter()
                .map(|h| {
                    if h.protocol.is_empty() {
                        h.name.clone()
                    } else {
                        format!("{} ({})", h.name, h.protocol)
                    }
                })
                .collect::<Vec<_>>()
                .join(" → ")
        };
        let mut extra = hops;
        if !path.status.is_empty() {
            extra.push_str(&format!(" [{}]", path.status));
        }
        if let Some(issue) = &path.issue {
            extra.push_str(&format!(" ! {issue}"));
        }
        extra
    } else {
        chain_summary
    };

    let mut lines: Vec<Line<'static>> = vec![
        Line::from(vec![
            Span::styled(format!("{}: ", tr(l, "目标", "Target")), t.muted_style()),
            Span::styled(target, t.accent_style()),
            Span::styled(
                if is_ip { " [IP]" } else { "" },
                t.info_style(),
            ),
            Span::styled("  │  ", t.muted_style()),
            Span::styled(format!("{}: ", tr(l, "来源", "Source")), t.muted_style()),
            Span::styled(c.source.as_deref().unwrap_or("-").to_owned(), t.text_style()),
        ]),
        Line::from(vec![
            Span::styled("ID: ", t.muted_style()),
            Span::styled(format!("#{}", c.id), t.text_style()),
            Span::styled("  Gen: ", t.muted_style()),
            Span::styled(gen_str, t.text_style()),
            Span::styled("  │  ", t.muted_style()),
            Span::styled(format!("{}: ", tr3(l, "入站", "入站", "Inbound")), t.muted_style()),
            Span::styled(format!("{} · {}", c.network, c.inbound), t.info_style()),
        ]),
        Line::from(vec![
            Span::styled(format!("{}: ", tr(l, "出站", "Outbound")), t.muted_style()),
            Span::styled(
                c.outbound.clone(),
                outbound_style(app, &c.outbound, degraded),
            ),
            Span::styled("  │  ", t.muted_style()),
            Span::styled(format!("{}: ", tr3(l, "链路", "鏈路", "Chain")), t.muted_style()),
            Span::styled(
                chain_detail,
                if degraded { t.warning_style() } else { t.text_style() },
            ),
        ]),
        Line::from(vec![
            Span::styled(format!("{}: ", tr(l, "流量", "Traffic")), t.muted_style()),
            Span::styled(
                format!("↑ {} ({} B)", format_bytes(c.upload), c.upload),
                t.text_style(),
            ),
            Span::styled("  ", t.muted_style()),
            Span::styled(
                format!("↓ {} ({} B)", format_bytes(c.download), c.download),
                t.text_style(),
            ),
            Span::styled("  │  ", t.muted_style()),
            Span::styled(
                format!(
                    "{} ({}ms)",
                    format_duration(c.elapsed_ms / 1000),
                    c.elapsed_ms
                ),
                t.muted_style(),
            ),
        ]),
    ];

    if let Some(reply) = app.last_fake_ip.as_ref() {
        lines.push(Line::from(fake_ip_summary_spans(app, reply)));
    }

    let body_h = inner.height.saturating_sub(1);
    if body_h > 0 {
        frame.render_widget(
            Paragraph::new(lines).wrap(Wrap { trim: true }),
            Rect::new(inner.x, inner.y, inner.width, body_h),
        );
    }

    // Bottom action row
    let (fake_lbl, disc_lbl) = drawer_action_labels(app, is_ip);
    let action_y = inner.y.saturating_add(inner.height.saturating_sub(1));
    let action_line = Line::from(vec![
        Span::styled(fake_lbl, t.pill_style(false)),
        Span::raw(" "),
        Span::styled(disc_lbl, t.danger_style().bg(t.surface_alt)),
        Span::raw(" "),
        Span::styled(
            format!(" [D] {} ", tr(l, "全断", "All")),
            t.muted_style(),
        ),
        Span::raw(" "),
        Span::styled(
            format!("[Enter/Esc] {}", tr3(l, "关闭", "關閉", "Close")),
            t.muted_style(),
        ),
    ]);
    frame.render_widget(
        Paragraph::new(action_line),
        Rect::new(inner.x, action_y, inner.width, 1),
    );
}

fn dns_status_style(app: &AppState, status: &str) -> Style {
    let t = &app.theme;
    let s = status.to_ascii_lowercase();
    if s.contains("ok")
        || s.contains("noerror")
        || s.contains("resolved")
        || s.contains("cache")
        || s.contains("fake")
    {
        if s.contains("fake") {
            t.info_style()
        } else {
            t.success_style()
        }
    } else if s.contains("nxdomain")
        || s.contains("servfail")
        || s.contains("fail")
        || s.contains("err")
        || s.contains("timeout")
        || s.contains("refused")
        || s.contains("block")
    {
        t.danger_style()
    } else {
        t.warning_style()
    }
}

fn render_dns_table(app: &AppState, frame: &mut Frame<'_>, area: Rect, view: &DnsView<'_>) {
    let t = &app.theme;
    let l = app.lang;
    let title = if view.is_frozen {
        format!(
            " {} ({}) [{}] ",
            tr3(l, "DNS 查询记录", "DNS 查詢紀錄", "DNS Queries"),
            view.rows.len(),
            tr3(l, "冻结", "凍結", "FROZEN")
        )
    } else {
        format!(
            " {} ({}) ",
            tr3(l, "DNS 查询记录", "DNS 查詢紀錄", "DNS Queries"),
            view.rows.len()
        )
    };
    let block = t.panel_block(title, !app.traffic.filter_focused);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width < 12 || inner.height < 2 {
        return;
    }

    if view.rows.is_empty() {
        let query = app.traffic.dns_filter.text.trim();
        let msg = if query.is_empty() {
            tr3(
                l,
                "暂无 DNS 查询记录",
                "暫無 DNS 查詢紀錄",
                "No DNS query records yet",
            )
            .to_owned()
        } else {
            format!(
                "{}: \"{query}\" (Esc {})",
                tr3(l, "无匹配 DNS 记录", "無符合 DNS 紀錄", "No DNS queries matching"),
                tr(l, "清空", "clear")
            )
        };
        frame.render_widget(
            Paragraph::new(Line::styled(format!(" {msg}"), t.muted_style()))
                .wrap(Wrap { trim: true }),
            inner,
        );
        return;
    }

    let compact = inner.width < 72;
    let data_rows = inner.height.saturating_sub(1) as usize;
    let sel = app
        .traffic
        .selected_dns
        .min(view.rows.len().saturating_sub(1));
    let scroll = adjust_scroll(app.traffic.dns_scroll, sel, view.rows.len(), data_rows);

    let header = if compact {
        Row::new(vec![
            Cell::from(tr(l, "域名", "Domain")),
            Cell::from(tr3(l, "类型", "類型", "Type")),
            Cell::from(tr3(l, "状态", "狀態", "Status")),
            Cell::from(tr3(l, "应答", "應答", "Answers")),
        ])
    } else {
        Row::new(vec![
            Cell::from(tr(l, "域名", "Domain")),
            Cell::from(tr3(l, "类型", "類型", "Type")),
            Cell::from(tr3(l, "来源", "來源", "Source")),
            Cell::from(tr(l, "上游", "Upstream")),
            Cell::from(tr3(l, "状态", "狀態", "Status")),
            Cell::from(tr3(l, "应答", "應答", "Answers")),
        ])
    }
    .style(t.muted_style().add_modifier(Modifier::BOLD));

    let domain_budget = (inner.width as usize / 3).max(14);
    let ans_budget = (inner.width as usize / 3).max(14);

    let rows: Vec<Row<'_>> = view
        .rows
        .iter()
        .enumerate()
        .skip(scroll)
        .take(data_rows)
        .map(|(idx, q)| {
            let is_sel = idx == sel;
            let row_style = if is_sel {
                t.selection_style()
            } else {
                t.text_style()
            };
            let dom = truncate_display(&q.domain, domain_budget);
            let qtype = truncate_display(&q.query_type, 6);
            let st_text = if q.duration_us > 0 && !compact {
                let ms = q.duration_us as f64 / 1000.0;
                if ms >= 1.0 {
                    format!("{} ({ms:.0}ms)", q.status)
                } else {
                    format!("{} (<1ms)", q.status)
                }
            } else {
                q.status.clone()
            };
            let st_style = if is_sel {
                row_style
            } else {
                dns_status_style(app, &q.status)
            };
            let answers_raw = if !q.answers.is_empty() {
                let mut joined = q.answers.join(", ");
                if q.answers_truncated {
                    joined.push_str(" …");
                }
                joined
            } else if let Some(err) = &q.error {
                format!("! {err}")
            } else {
                "-".to_owned()
            };
            let answers = truncate_display(&answers_raw, ans_budget);

            if compact {
                Row::new(vec![
                    Cell::from(Span::styled(dom, row_style)),
                    Cell::from(Span::styled(qtype, if is_sel { row_style } else { t.info_style() })),
                    Cell::from(Span::styled(truncate_display(&st_text, 10), st_style)),
                    Cell::from(Span::styled(answers, row_style)),
                ])
                .style(row_style)
            } else {
                let src = truncate_display(&q.source, 14);
                let up = truncate_display(q.upstream.as_deref().unwrap_or("-"), 16);
                Row::new(vec![
                    Cell::from(Span::styled(dom, row_style)),
                    Cell::from(Span::styled(qtype, if is_sel { row_style } else { t.info_style() })),
                    Cell::from(Span::styled(src, if is_sel { row_style } else { t.muted_style() })),
                    Cell::from(Span::styled(up, if is_sel { row_style } else { t.muted_style() })),
                    Cell::from(Span::styled(truncate_display(&st_text, 16), st_style)),
                    Cell::from(Span::styled(answers, row_style)),
                ])
                .style(row_style)
            }
        })
        .collect();

    let widths = if compact {
        vec![
            Constraint::Fill(3),
            Constraint::Length(6),
            Constraint::Length(10),
            Constraint::Fill(2),
        ]
    } else {
        vec![
            Constraint::Fill(3),
            Constraint::Length(6),
            Constraint::Length(12),
            Constraint::Length(16),
            Constraint::Length(15),
            Constraint::Fill(3),
        ]
    };

    let table = Table::new(rows, widths).header(header).column_spacing(1);
    frame.render_widget(table, inner);
}

fn render_dns_drawer(
    app: &AppState,
    frame: &mut Frame<'_>,
    area: Rect,
    query: Option<&DnsQuery>,
) {
    let t = &app.theme;
    let l = app.lang;
    let title = match query {
        Some(q) => format!(
            " {} #{} ({}) ",
            tr3(l, "DNS 查询详情", "DNS 查詢詳情", "DNS Query"),
            q.id,
            q.query_type
        ),
        None => format!(" {} ", tr3(l, "DNS 查询详情", "DNS 查詢詳情", "DNS Detail")),
    };
    let block = t.panel_block(title, true);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if area.width >= 10 {
        let close_x = area.x.saturating_add(area.width).saturating_sub(5);
        frame.render_widget(
            Paragraph::new(Line::styled(" × ", t.muted_style())),
            Rect::new(close_x, area.y, 4, 1),
        );
    }

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let Some(q) = query else {
        frame.render_widget(
            Paragraph::new(Line::styled(
                tr3(l, "未选中任何查询", "未選取任何查詢", "No query selected"),
                t.muted_style(),
            )),
            inner,
        );
        return;
    };

    let answers = if q.answers.is_empty() {
        "-".to_owned()
    } else {
        q.answers.join(", ")
    };
    let mut lines = vec![
        Line::from(vec![
            Span::styled(format!("{}: ", tr(l, "域名", "Domain")), t.muted_style()),
            Span::styled(q.domain.clone(), t.accent_style()),
            Span::styled("  │  ", t.muted_style()),
            Span::styled(format!("{}: ", tr3(l, "状态", "狀態", "Status")), t.muted_style()),
            Span::styled(q.status.clone(), dns_status_style(app, &q.status)),
            Span::styled(format!(" ({} µs)", q.duration_us), t.muted_style()),
        ]),
        Line::from(vec![
            Span::styled(format!("{}: ", tr(l, "上游", "Upstream")), t.muted_style()),
            Span::styled(q.upstream.as_deref().unwrap_or("-").to_owned(), t.text_style()),
            Span::styled("  │  ", t.muted_style()),
            Span::styled(format!("{}: ", tr(l, "来源", "Source")), t.muted_style()),
            Span::styled(q.source.clone(), t.text_style()),
        ]),
        Line::from(vec![
            Span::styled(format!("{}: ", tr3(l, "应答", "應答", "Answers")), t.muted_style()),
            Span::styled(answers, t.text_style()),
        ]),
    ];
    if let Some(err) = &q.error {
        lines.push(Line::styled(format!("Error: {err}"), t.danger_style()));
    }

    let body_h = inner.height.saturating_sub(1);
    if body_h > 0 {
        frame.render_widget(
            Paragraph::new(lines).wrap(Wrap { trim: true }),
            Rect::new(inner.x, inner.y, inner.width, body_h),
        );
    }

    let action_y = inner.y.saturating_add(inner.height.saturating_sub(1));
    let action_line = Line::from(vec![
        Span::styled(" [f] Fake-IP ", t.pill_style(false)),
        Span::raw(" "),
        Span::styled(
            format!("[Enter/Esc] {}", tr3(l, "关闭", "關閉", "Close")),
            t.muted_style(),
        ),
    ]);
    frame.render_widget(
        Paragraph::new(action_line),
        Rect::new(inner.x, action_y, inner.width, 1),
    );
}

fn target_core_instance(app: &AppState) -> Option<String> {
    let inst = app.active_instance_name()?.to_owned();
    if app.active_instance_ref().is_some() {
        if app.is_core_running() {
            Some(inst)
        } else {
            None
        }
    } else if app.runtime.is_some() {
        Some(inst)
    } else {
        None
    }
}

fn require_core_instance(app: &mut AppState) -> Option<String> {
    if let Some(inst) = target_core_instance(app) {
        return Some(inst);
    }
    app.set_toast(
        false,
        tr3(
            app.lang,
            "请先启动一个 Core 代理实例",
            "請先啟動一個 Core 代理實例",
            "Start a Core proxy instance first",
        ),
    );
    None
}

fn toggle_freeze(app: &mut AppState) {
    if app.traffic.frozen.is_some() {
        app.traffic.frozen = None;
        return;
    }
    let snap = app.snapshot();
    let tel = app.telemetry();
    app.traffic.frozen = Some(FrozenTraffic {
        instance: app.active_instance.clone(),
        boot_id: app.active_boot_id().map(str::to_owned),
        active: snap.map_or(0, |s| s.active),
        total: snap.map_or(0, |s| s.total),
        truncated: snap.is_some_and(|s| s.truncated),
        connections: snap.map(|s| s.connections.clone()).unwrap_or_default(),
        chains: tel
            .and_then(|t| t.chains.as_ref())
            .map(|c| c.connections.clone())
            .unwrap_or_default(),
        chain_previews: tel
            .and_then(|t| t.chains.as_ref())
            .map(|c| c.previews.clone())
            .unwrap_or_default(),
        connection_generations: tel
            .map(|t| t.connection_generations.clone())
            .unwrap_or_default(),
        active_generation: tel.and_then(|t| t.active_generation),
        dns_records: tel
            .and_then(|t| t.dns.as_ref())
            .map(|d| d.records.clone())
            .unwrap_or_default(),
        dns_truncated: tel
            .and_then(|t| t.dns.as_ref())
            .is_some_and(|d| d.truncated),
    });
}

fn trigger_fake_ip_lookup(app: &mut AppState) {
    let Some(instance) = require_core_instance(app) else {
        return;
    };
    if !is_dns_tab(&app.traffic) {
        let conn_host_ip = {
            let view = build_conn_view(app);
            let sel = resolve_conn_idx(app, &view);
            view.rows.get(sel).and_then(|c| parse_host_ip(&c.host))
        };
        if let Some(ip) = conn_host_ip {
            app.send(UiCommand::FakeIpLookup {
                instance,
                addresses: vec![ip],
            });
            return;
        }
    }

    let initial = if is_dns_tab(&app.traffic) {
        let view = build_dns_view(app);
        let sel = app
            .traffic
            .selected_dns
            .min(view.rows.len().saturating_sub(1));
        view.rows
            .get(sel)
            .and_then(|q| q.answers.iter().find(|a| a.parse::<IpAddr>().is_ok()))
            .cloned()
            .unwrap_or_default()
    } else {
        String::new()
    };

    let l = app.lang;
    app.open_input_prompt(
        tr3(l, "Fake-IP 反查", "Fake-IP 反查", "Fake-IP Lookup"),
        tr3(
            l,
            "输入一个或多个 Fake-IP 地址 (空格或逗号分隔)",
            "輸入一個或多個 Fake-IP 位址 (空白或逗號分隔)",
            "Enter one or more Fake-IP addresses (space or comma separated)",
        ),
        initial,
        PromptTarget::FakeIpLookup { instance },
    );
}

fn disconnect_selected(app: &mut AppState) {
    let Some(instance) = require_core_instance(app) else {
        return;
    };
    let cur_boot = app.active_boot_id().map(str::to_owned);
    enum LookupOutcome {
        Target(u64),
        Empty,
        Stale,
    }
    let outcome = {
        let view = build_conn_view(app);
        if view.is_frozen
            && active_frozen(app)
                .is_some_and(|f| f.instance.as_deref() != Some(instance.as_str()) || f.boot_id != cur_boot)
        {
            LookupOutcome::Stale
        } else if view.rows.is_empty() {
            if app.traffic.selected_conn_key.is_some() {
                LookupOutcome::Stale
            } else {
                LookupOutcome::Empty
            }
        } else if let Some((ref key_inst, ref key_boot, key_id)) = app.traffic.selected_conn_key {
            if key_inst == &instance
                && *key_boot == cur_boot
                && view.rows.iter().any(|c| c.id == key_id)
            {
                LookupOutcome::Target(key_id)
            } else {
                LookupOutcome::Stale
            }
        } else {
            let sel = app
                .traffic
                .selected_conn
                .min(view.rows.len().saturating_sub(1));
            LookupOutcome::Target(view.rows[sel].id)
        }
    };
    match outcome {
        LookupOutcome::Target(id) => {
            app.traffic.selected_conn_key = Some((instance.clone(), cur_boot.clone(), id));
            app.send(UiCommand::Disconnect {
                instance,
                boot_id: cur_boot,
                id: Some(id),
            });
        }
        LookupOutcome::Stale => {
            app.traffic.selected_conn_key = None;
            app.set_toast(
                false,
                tr3(
                    app.lang,
                    "选中连接已关闭或核心已重启，请重新选择后再断开",
                    "選取的連線已關閉或核心已重啟，請重新選取後再斷開",
                    "Selected connection closed or core restarted; re-select before disconnecting",
                ),
            );
        }
        LookupOutcome::Empty => {
            app.set_toast(
                false,
                tr3(
                    app.lang,
                    "没有选中的活动连接",
                    "沒有選取的活動連線",
                    "No active connection selected",
                ),
            );
        }
    }
}

fn confirm_disconnect_all(app: &mut AppState) {
    let Some(instance) = require_core_instance(app) else {
        return;
    };
    let boot_id = app.active_boot_id().map(str::to_owned);
    let active_count = build_conn_view(app).active;
    let l = app.lang;
    let body = match l {
        Lang::En => format!("Disconnect all active connections ({active_count}) on instance \"{instance}\"?"),
        Lang::ZhTw => format!("確定斷開實例 \"{instance}\" 的全部活動連線 ({active_count}) 嗎？"),
        Lang::ZhCn => format!("确定断开实例 \"{instance}\" 的全部活动连接 ({active_count}) 吗？"),
    };
    app.open_confirm(
        tr3(l, "断开全部连接", "斷開全部連線", "Disconnect All"),
        body,
        ConfirmAction::Command(UiCommand::Disconnect {
            instance,
            boot_id,
            id: None,
        }),
        true,
    );
}

fn current_list_len(app: &AppState) -> usize {
    if is_dns_tab(&app.traffic) {
        build_dns_view(app).rows.len()
    } else {
        build_conn_view(app).rows.len()
    }
}

fn move_selection(app: &mut AppState, delta: isize) {
    let len = current_list_len(app);
    if len == 0 {
        return;
    }
    let max_idx = len.saturating_sub(1);
    if is_dns_tab(&app.traffic) {
        let cur = app.traffic.selected_dns.min(max_idx) as isize;
        let next = (cur + delta).clamp(0, max_idx as isize) as usize;
        app.traffic.selected_dns = next;
    } else {
        let cur_idx = {
            let view = build_conn_view(app);
            resolve_conn_idx(app, &view)
        }
        .min(max_idx) as isize;
        let next = (cur_idx + delta).clamp(0, max_idx as isize) as usize;
        app.traffic.selected_conn = next;
        pin_selected_conn(app);
    }
}

fn jump_selection(app: &mut AppState, to_end: bool) {
    let len = current_list_len(app);
    let idx = if to_end { len.saturating_sub(1) } else { 0 };
    if is_dns_tab(&app.traffic) {
        app.traffic.selected_dns = idx;
        if !to_end {
            app.traffic.dns_scroll = 0;
        }
    } else {
        app.traffic.selected_conn = idx;
        if !to_end {
            app.traffic.conn_scroll = 0;
        }
        pin_selected_conn(app);
    }
}

pub fn handle_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    if app.traffic.filter_focused {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            app.should_quit = true;
            return KeyOutcome::Quit;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Enter => {
                app.traffic.filter_focused = false;
                return KeyOutcome::Handled;
            }
            KeyCode::Tab | KeyCode::BackTab => {
                app.traffic.filter_focused = false;
                app.traffic.sub_tab = if is_dns_tab(&app.traffic) { 0 } else { 1 };
                return KeyOutcome::Handled;
            }
            _ => {
                let prev = active_filter(&app.traffic).text.clone();
                active_filter_mut(&mut app.traffic).key(key);
                if active_filter(&app.traffic).text != prev {
                    if is_dns_tab(&app.traffic) {
                        app.traffic.selected_dns = 0;
                        app.traffic.dns_scroll = 0;
                    } else {
                        app.traffic.selected_conn = 0;
                        app.traffic.selected_conn_key = None;
                        app.traffic.conn_scroll = 0;
                    }
                }
                return KeyOutcome::Handled;
            }
        }
    }

    if key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    {
        return KeyOutcome::Ignored;
    }

    match key.code {
        KeyCode::Char('v') | KeyCode::Tab | KeyCode::BackTab => {
            app.traffic.sub_tab = if is_dns_tab(&app.traffic) { 0 } else { 1 };
            KeyOutcome::Handled
        }
        KeyCode::Char('/') => {
            app.traffic.filter_focused = true;
            KeyOutcome::Handled
        }
        KeyCode::Char(' ') => {
            toggle_freeze(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('o') if !is_dns_tab(&app.traffic) => {
            app.traffic.sort = app.traffic.sort.next();
            app.traffic.selected_conn = 0;
            app.traffic.conn_scroll = 0;
            KeyOutcome::Handled
        }
        KeyCode::Esc => {
            if app.traffic.inspector_open {
                app.traffic.inspector_open = false;
                KeyOutcome::Handled
            } else if !active_filter(&app.traffic).text.is_empty() {
                *active_filter_mut(&mut app.traffic) = TextInput::default();
                jump_selection(app, false);
                KeyOutcome::Handled
            } else {
                KeyOutcome::Ignored
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            move_selection(app, -1);
            KeyOutcome::Handled
        }
        KeyCode::Down | KeyCode::Char('j') => {
            move_selection(app, 1);
            KeyOutcome::Handled
        }
        KeyCode::PageUp => {
            move_selection(app, -10);
            KeyOutcome::Handled
        }
        KeyCode::PageDown => {
            move_selection(app, 10);
            KeyOutcome::Handled
        }
        KeyCode::Home | KeyCode::Char('g') => {
            jump_selection(app, false);
            KeyOutcome::Handled
        }
        KeyCode::End | KeyCode::Char('G') => {
            jump_selection(app, true);
            KeyOutcome::Handled
        }
        KeyCode::Enter => {
            if !is_dns_tab(&app.traffic) && !app.traffic.inspector_open {
                pin_selected_conn(app);
            }
            app.traffic.inspector_open = !app.traffic.inspector_open;
            KeyOutcome::Handled
        }
        KeyCode::Char('f') => {
            trigger_fake_ip_lookup(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('d') if !is_dns_tab(&app.traffic) => {
            disconnect_selected(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('D') if !is_dns_tab(&app.traffic) => {
            confirm_disconnect_all(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('R') => {
            app.send(UiCommand::QueryNetworkState);
            app.send(UiCommand::Refresh);
            KeyOutcome::Handled
        }
        _ => KeyOutcome::Ignored,
    }
}

pub fn handle_mouse(app: &mut AppState, mouse: MouseEvent, area: Rect) -> bool {
    if area.width < 10 || area.height < 4 {
        return false;
    }

    let zones = compute_layout(app, area);
    match mouse.kind {
        MouseEventKind::ScrollUp => {
            move_selection(app, -1);
            true
        }
        MouseEventKind::ScrollDown => {
            move_selection(app, 1);
            true
        }
        MouseEventKind::Down(MouseButton::Left) => {
            let col = mouse.column;
            let row = mouse.row;
            if rect_contains(zones.conn_tab_rect, col, row) {
                app.traffic.filter_focused = false;
                app.traffic.sub_tab = 0;
                return true;
            }
            if rect_contains(zones.dns_tab_rect, col, row) {
                app.traffic.filter_focused = false;
                app.traffic.sub_tab = 1;
                return true;
            }
            if rect_contains(zones.filter_rect, col, row) {
                app.traffic.filter_focused = true;
                return true;
            }
            app.traffic.filter_focused = false;

            if rect_contains(zones.freeze_rect, col, row) {
                toggle_freeze(app);
                return true;
            }
            if zones.sort_rect.is_some_and(|r| rect_contains(r, col, row)) {
                app.traffic.sort = app.traffic.sort.next();
                app.traffic.selected_conn = 0;
                app.traffic.selected_conn_key = None;
                app.traffic.conn_scroll = 0;
                return true;
            }
            if zones
                .fake_ip_btn_rect
                .is_some_and(|r| rect_contains(r, col, row))
                || zones
                    .drawer_fake_ip_rect
                    .is_some_and(|r| rect_contains(r, col, row))
            {
                trigger_fake_ip_lookup(app);
                return true;
            }
            if zones
                .disconnect_btn_rect
                .is_some_and(|r| rect_contains(r, col, row))
                || zones
                    .drawer_disconnect_rect
                    .is_some_and(|r| rect_contains(r, col, row))
            {
                disconnect_selected(app);
                return true;
            }
            if zones
                .disconnect_all_btn_rect
                .is_some_and(|r| rect_contains(r, col, row))
            {
                confirm_disconnect_all(app);
                return true;
            }
            if zones
                .drawer_close_rect
                .is_some_and(|r| rect_contains(r, col, row))
            {
                app.traffic.inspector_open = false;
                return true;
            }

            if rect_contains(zones.table_body_rect, col, row) {
                let rel_row = (row - zones.table_body_rect.y) as usize;
                let view_rows = zones.table_body_rect.height as usize;
                if is_dns_tab(&app.traffic) {
                    let len = build_dns_view(app).rows.len();
                    if len > 0 {
                        let sel = app.traffic.selected_dns.min(len.saturating_sub(1));
                        let scroll = adjust_scroll(app.traffic.dns_scroll, sel, len, view_rows);
                        let target = scroll + rel_row;
                        if target < len {
                            app.traffic.selected_dns = target;
                            app.traffic.dns_scroll = scroll;
                            return true;
                        }
                    }
                } else {
                    let len = build_conn_view(app).rows.len();
                    if len > 0 {
                        let sel = {
                            let view = build_conn_view(app);
                            resolve_conn_idx(app, &view)
                        };
                        let scroll = adjust_scroll(app.traffic.conn_scroll, sel, len, view_rows);
                        let target = scroll + rel_row;
                        if target < len {
                            app.traffic.selected_conn = target;
                            app.traffic.conn_scroll = scroll;
                            pin_selected_conn(app);
                            return true;
                        }
                    }
                }
            }
            false
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::core_link::FakeIpMapping;
    use crate::client::protocol::{Instance, InstanceDetails, Row as InstanceRow};
    use crate::v2::{
        action::{BackendEvent, WorkspaceTab},
        modals::{ConfirmAction, ModalState},
        shell,
    };
    use astra_model::{
        network_state::{Address, Interface, InterfaceKind, Route, Snapshot as NetworkSnapshot},
        runtime::{
            ChainHop, ChainPath, ChainTelemetry, DnsQueryLog, DnsResolverStatus, DnsServer, Mode,
            RuntimeTelemetry, RuntimeView, Snapshot,
        },
    };
    use ratatui::{backend::TestBackend, Terminal};
    use std::{collections::HashMap, net::Ipv4Addr, path::PathBuf};
    use tokio::sync::mpsc;

    fn make_app() -> (AppState, mpsc::Receiver<UiCommand>) {
        let (tx, mut rx) = mpsc::channel(256);
        let context = crate::windows::Context {
            executable: PathBuf::from("astra-tui"),
            home: PathBuf::from("state"),
            config: PathBuf::from("config"),
            bin: PathBuf::from("bin"),
            language: crate::i18n::Language::English,
        };
        let mut app = AppState::new(
            PathBuf::from("management.sock"),
            context,
            crate::windows::Launch::default(),
            tx,
        );
        app.apply_backend_event(BackendEvent::InstancesUpdated {
            rows: vec![InstanceRow {
                instance: Instance {
                    name: "core".into(),
                    kind: CoreKind::Core,
                    config: PathBuf::from("core.toml"),
                },
                pid: Some(4242),
                state: "Running".into(),
                uptime: 65,
                changed: false,
            }],
            details: HashMap::from([("core".into(), InstanceDetails::default())]),
        });
        while rx.try_recv().is_ok() {}
        app.tab = WorkspaceTab::Traffic;
        (app, rx)
    }

    fn populate_runtime(app: &mut AppState) {
        let mut chain_map = BTreeMap::new();
        chain_map.insert(
            101,
            ChainPath {
                hops: vec![
                    ChainHop {
                        name: "Relay".into(),
                        protocol: "selector".into(),
                    },
                    ChainHop {
                        name: "Tokyo-01".into(),
                        protocol: "vless".into(),
                    },
                ],
                groups: vec!["Proxy".into()],
                status: "ready".into(),
                issue: None,
            },
        );

        let mut gens = BTreeMap::new();
        gens.insert(101, 4);
        gens.insert(102, 4);

        let view = RuntimeView {
            snapshot: Snapshot {
                pid: 4242,
                mode: Mode::Rule,
                active: 2,
                total: 37,
                truncated: true,
                upload: 2048,
                download: 8192,
                connections: vec![
                    Connection {
                        id: 101,
                        source: Some("curl.exe".into()),
                        host: "198.18.0.12".into(),
                        port: 443,
                        network: "tcp".into(),
                        inbound: "socks5".into(),
                        outbound: "Proxy".into(),
                        upload: 1200,
                        download: 9800,
                        elapsed_ms: 15_000,
                    },
                    Connection {
                        id: 102,
                        source: Some("firefox.exe".into()),
                        host: "alpha.example.com".into(),
                        port: 443,
                        network: "udp".into(),
                        inbound: "tun".into(),
                        outbound: "direct".into(),
                        upload: 500,
                        download: 4000,
                        elapsed_ms: 3_000,
                    },
                ],
                ..Default::default()
            },
            telemetry: Some(RuntimeTelemetry {
                active_generation: Some(4),
                connection_generations: gens,
                chains: Some(Box::new(ChainTelemetry {
                    connections: chain_map,
                    previews: BTreeMap::new(),
                })),
                dns_resolver: Some(Box::new(DnsResolverStatus {
                    enabled: true,
                    fake_ip: true,
                    ipv6: false,
                    respect_rules: true,
                    listen: vec!["127.0.0.1:5353".parse().unwrap()],
                    proxy_nameserver: vec![DnsServer {
                        address: "https://1.1.1.1/dns-query".into(),
                        transport: "DoH".into(),
                    }],
                    fallback: vec![DnsServer {
                        address: "8.8.8.8:53".into(),
                        transport: "UDP".into(),
                    }],
                    direct_nameserver: Vec::new(),
                    policy_count: 5,
                })),
                dns: Some(Box::new(DnsQueryLog {
                    records: vec![
                        DnsQuery {
                            resolver: "r1".into(),
                            id: 1,
                            timestamp_ms: 1000,
                            domain: "api.github.com".into(),
                            query_type: "A".into(),
                            source: "127.0.0.1:50000".into(),
                            upstream: Some("https://1.1.1.1/dns-query".into()),
                            status: "ok".into(),
                            answers: vec!["198.18.0.12".into()],
                            answers_truncated: false,
                            duration_us: 12_400,
                            error: None,
                        },
                        DnsQuery {
                            resolver: "r1".into(),
                            id: 2,
                            timestamp_ms: 900,
                            domain: "bad.invalid".into(),
                            query_type: "AAAA".into(),
                            source: "tun".into(),
                            upstream: Some("8.8.8.8:53".into()),
                            status: "nxdomain".into(),
                            answers: Vec::new(),
                            answers_truncated: false,
                            duration_us: 45_000,
                            error: Some("record not found".into()),
                        },
                    ],
                    truncated: false,
                })),
                ..Default::default()
            }),
        };
        app.apply_backend_event(BackendEvent::RuntimeUpdated {
            instance: "core".into(),
            view: Box::new(view),
        });
        app.apply_backend_event(BackendEvent::NetworkStateUpdated(Box::new(
            NetworkSnapshot {
                schema_version: 1,
                agent_id: "local".into(),
                sampled_at_ms: "100".into(),
                dns_sampled_at_ms: "100".into(),
                interfaces: vec![Interface {
                    id: "eth0".into(),
                    name: "Ethernet".into(),
                    index: 1,
                    kind: InterfaceKind::Physical,
                    connected: true,
                    addresses: vec![Address {
                        address: "192.168.1.50".into(),
                        prefix_len: Some(24),
                    }],
                    source: "os".into(),
                }],
                dns: Vec::new(),
                routes: vec![Route {
                    destination: "0.0.0.0/0".into(),
                    gateway: Some("192.168.1.1".into()),
                    interface_id: Some("eth0".into()),
                    flags: Vec::new(),
                    source: "os".into(),
                }],
                issues: Vec::new(),
                truncated: false,
            },
        )));
    }

    fn buffer_text(backend: &TestBackend) -> String {
        let buf = backend.buffer();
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
    fn renders_connections_inspector_and_narrow_80x24() {
        let (mut app, _rx) = make_app();
        populate_runtime(&mut app);

        for (w, h) in [(130, 34), (80, 24)] {
            let backend = TestBackend::new(w, h);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| crate::v2::render_app(&app, frame))
                .unwrap();
            let text = buffer_text(terminal.backend());
            assert!(text.contains("198.18.0.12:443"));
            assert!(text.contains("Relay → Tokyo-01"));
            assert!(text.contains("Ethernet 192.168.1.50 via 192.168.1.1"));
        }

        // Open inspector drawer via Enter and verify metadata renders at 80x24 and 130x34.
        let outcome = handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(outcome, KeyOutcome::Handled);
        assert!(app.traffic.inspector_open);

        for (w, h) in [(130, 34), (80, 24)] {
            let backend = TestBackend::new(w, h);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| crate::v2::render_app(&app, frame))
                .unwrap();
            let text = buffer_text(terminal.backend());
            assert!(text.contains("#101"));
            assert!(text.contains("gen 4"));
            assert!(text.contains("Tokyo-01 (vless)"));
        }
    }

    #[test]
    fn renders_offline_and_tiny_sizes_safely() {
        let (mut app, _rx) = make_app();
        app.apply_backend_event(BackendEvent::CoreOffline {
            instance: "core".into(),
            reason: None,
        });
        app.instances[0].pid = None;

        for (w, h) in [(80, 24), (48, 12), (20, 6), (0, 0)] {
            let backend = TestBackend::new(w, h);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| render(&app, frame, frame.area()))
                .unwrap();
        }
    }

    #[test]
    fn freeze_preserves_snapshot_while_live_runtime_changes() {
        let (mut app, _rx) = make_app();
        populate_runtime(&mut app);

        // Press Space to freeze
        assert_eq!(
            handle_key(&mut app, KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE)),
            KeyOutcome::Handled
        );
        assert!(app.traffic.frozen.is_some());

        // Replace runtime with completely different connection
        let mut updated = RuntimeView::default();
        updated.snapshot = Snapshot {
            pid: 4242,
            active: 1,
            total: 99,
            connections: vec![Connection {
                id: 999,
                source: None,
                host: "replaced.example.org".into(),
                port: 80,
                network: "tcp".into(),
                inbound: "http".into(),
                outbound: "direct".into(),
                upload: 10,
                download: 20,
                elapsed_ms: 500,
            }],
            ..Default::default()
        };
        app.apply_backend_event(BackendEvent::RuntimeUpdated {
            instance: "core".into(),
            view: Box::new(updated),
        });

        let view = build_conn_view(&app);
        assert!(view.is_frozen);
        assert_eq!(view.rows.len(), 2);
        assert_eq!(view.rows[0].id, 101);

        // Press Space again to unfreeze -> live updates immediately appear
        handle_key(&mut app, KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        assert!(app.traffic.frozen.is_none());
        let live_view = build_conn_view(&app);
        assert!(!live_view.is_frozen);
        assert_eq!(live_view.rows.len(), 1);
        assert_eq!(live_view.rows[0].id, 999);
    }

    #[test]
    fn sort_cycles_bytes_newest_and_host() {
        let (mut app, _rx) = make_app();
        populate_runtime(&mut app);

        // Default BytesDesc: 101 (11000 B) before 102 (4500 B)
        assert_eq!(build_conn_view(&app).rows[0].id, 101);

        // Press 'o' -> Newest: 102 (3s) before 101 (15s)
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE));
        assert_eq!(app.traffic.sort, ConnSort::Newest);
        assert_eq!(build_conn_view(&app).rows[0].id, 102);

        // Press 'o' -> HostAsc: "198.18.0.12" < "alpha.example.com"
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE));
        assert_eq!(app.traffic.sort, ConnSort::HostAsc);
        assert_eq!(build_conn_view(&app).rows[0].id, 101);
    }

    #[test]
    fn dns_view_renders_resolver_queries_and_fake_ip_results() {
        let (mut app, mut rx) = make_app();
        populate_runtime(&mut app);
        app.apply_backend_event(BackendEvent::FakeIpResolved(Box::new(FakeIpLookupReply {
            schema_version: 1,
            instance: "core".into(),
            sampled_at_ms: "123".into(),
            status: "ok",
            message: None,
            boot_id: None,
            mappings: vec![FakeIpMapping {
                address: "198.18.0.12".into(),
                domain: Some("resolved.internal".into()),
            }],
        })));

        // Toggle to DNS view via 'v'
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
        assert_eq!(app.traffic.sub_tab, 1);

        let backend = TestBackend::new(110, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| crate::v2::render_app(&app, frame))
            .unwrap();
        let text = buffer_text(terminal.backend());
        assert!(text.contains("Fake-IP:ON"));
        assert!(text.contains("DoH:https://1.1.1.1/dns-query"));
        assert!(text.contains("api.github.com"));
        assert!(text.contains("198.18.0.12"));
        assert!(text.contains("resolved.internal"));

        // Press 'f' in DNS view -> opens FakeIpLookup input prompt prefilled with IP answer
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));
        assert!(matches!(
            app.modal,
            Some(ModalState::InputPrompt {
                on_submit: PromptTarget::FakeIpLookup { .. },
                ..
            })
        ));
        shell::handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::FakeIpLookup { ref addresses, .. })
                if addresses == &[IpAddr::V4(Ipv4Addr::new(198, 18, 0, 12))]
        ));
    }

    #[test]
    fn filter_captures_global_keys_and_filters_utf8_safely() {
        let (mut app, mut rx) = make_app();
        populate_runtime(&mut app);

        assert_eq!(
            shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE)),
            KeyOutcome::Handled
        );
        assert!(captures_text_input(&app));

        for ch in ['1', 'm', 's', 't', 'l', 'q', '?', ':'] {
            let outcome = shell::handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
            );
            assert_eq!(outcome, KeyOutcome::Handled);
        }
        assert_eq!(app.tab, WorkspaceTab::Traffic);
        assert!(!app.should_quit);
        assert!(app.modal.is_none());
        assert_eq!(app.traffic.conn_filter.text, "1mstlq?:");
        assert!(rx.try_recv().is_err());

        // Clear via Ctrl+U and type filter matching firefox
        shell::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
        );
        assert_eq!(app.traffic.conn_filter.text, "");
        for ch in ['f', 'i', 'r', 'e'] {
            shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(build_conn_view(&app).rows.len(), 1);
        assert_eq!(build_conn_view(&app).rows[0].id, 102);

        // Enter exits filter focus
        shell::handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!captures_text_input(&app));
    }

    #[test]
    fn disconnect_single_confirm_all_and_one_key_fake_ip_work() {
        let (mut app, mut rx) = make_app();
        populate_runtime(&mut app);

        // Selected connection 101 has IP host 198.18.0.12 -> 'f' directly dispatches FakeIpLookup
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::FakeIpLookup { ref addresses, .. })
                if addresses == &[IpAddr::V4(Ipv4Addr::new(198, 18, 0, 12))]
        ));

        // 'd' disconnects selected connection 101
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::Disconnect { id: Some(101), .. })
        ));

        // 'D' opens confirmation modal for Disconnect All
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('D'), KeyModifiers::SHIFT));
        assert!(matches!(
            app.modal,
            Some(ModalState::Confirm {
                on_confirm: ConfirmAction::Command(UiCommand::Disconnect { id: None, .. }),
                danger: true,
                ..
            })
        ));
        shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::Disconnect { id: None, .. })
        ));

        // Move down to connection 102 (hostname) -> 'f' opens prompt instead of direct lookup
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        assert_eq!(app.traffic.selected_conn, 1);
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));
        assert!(matches!(
            app.modal,
            Some(ModalState::InputPrompt {
                on_submit: PromptTarget::FakeIpLookup { .. },
                ..
            })
        ));
    }

    #[test]
    fn mouse_clicks_switch_subtabs_select_rows_and_toggle_controls() {
        let (mut app, _rx) = make_app();
        populate_runtime(&mut app);
        let area = Rect::new(0, 0, 110, 26);
        let zones = compute_layout(&app, area);

        // Click second table row
        assert!(handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: zones.table_body_rect.x + 2,
                row: zones.table_body_rect.y + 1,
                modifiers: KeyModifiers::NONE,
            },
            area,
        ));
        assert_eq!(app.traffic.selected_conn, 1);

        // Click freeze pill
        assert!(handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: zones.freeze_rect.x + 1,
                row: zones.freeze_rect.y,
                modifiers: KeyModifiers::NONE,
            },
            area,
        ));
        assert!(app.traffic.frozen.is_some());

        // Click DNS tab
        assert!(handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: zones.dns_tab_rect.x + 1,
                row: zones.dns_tab_rect.y,
                modifiers: KeyModifiers::NONE,
            },
            area,
        ));
        assert_eq!(app.traffic.sub_tab, 1);

        // Scroll wheel down/up in DNS view
        assert!(handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: 10,
                row: 10,
                modifiers: KeyModifiers::NONE,
            },
            area,
        ));
        assert_eq!(app.traffic.selected_dns, 1);
        assert!(handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::ScrollUp,
                column: 10,
                row: 10,
                modifiers: KeyModifiers::NONE,
            },
            area,
        ));
        assert_eq!(app.traffic.selected_dns, 0);
    }

    #[test]
    fn navigation_cjk_truncation_and_drawer_mouse_actions_work() {
        let (mut app, mut rx) = make_app();
        app.lang = Lang::ZhCn;
        app.theme.toggle(); // Also exercise Mono theme rendering!
        populate_runtime(&mut app);

        // Add a CJK + IPv6 connection to test UTF-8 safe truncation and target formatting
        if let Some(rv) = app.runtime.as_mut() {
            rv.snapshot.connections.push(Connection {
                id: 103,
                source: Some("中文浏览器进程名称超长测试".into()),
                host: "2001:db8::1".into(),
                port: 8443,
                network: "tcp".into(),
                inbound: "mixed".into(),
                outbound: "香港节点-高速专线超长名称".into(),
                upload: 100,
                download: 200,
                elapsed_ms: 1000,
            });
            rv.snapshot.active = 3;
        }

        // G jumps to end, g jumps to start, PgDn/PgUp clamp cleanly
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
        assert_eq!(app.traffic.selected_conn, 2);
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
        assert_eq!(app.traffic.selected_conn, 0);
        handle_key(&mut app, KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
        assert_eq!(app.traffic.selected_conn, 2);
        handle_key(&mut app, KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
        assert_eq!(app.traffic.selected_conn, 0);

        // Open drawer, render CJK/Mono/IPv6 at 80x24, then click drawer disconnect and close
        handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.traffic.inspector_open);

        let area = Rect::new(0, 0, 80, 24);
        let backend = TestBackend::new(area.width, area.height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| crate::v2::render_app(&app, frame))
            .unwrap();
        let text = buffer_text(terminal.backend());
        assert!(text.contains("[2001:db8::1]:8443"));

        let body_area = Rect::new(0, 2, 80, 21);
        let zones = compute_layout(&app, body_area);
        let disc = zones.drawer_disconnect_rect.unwrap();
        assert!(handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: disc.x + 1,
                row: disc.y,
                modifiers: KeyModifiers::NONE,
            },
            body_area,
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::Disconnect { id: Some(101), .. })
        ));

        let close = zones.drawer_close_rect.unwrap();
        assert!(handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: close.x + 1,
                row: close.y,
                modifiers: KeyModifiers::NONE,
            },
            body_area,
        ));
        assert!(!app.traffic.inspector_open);
    }

    #[test]
    fn stopped_and_server_states_guard_commands_calmly() {
        let (mut app, mut rx) = make_app();
        app.instances[0].instance.kind = CoreKind::Server;
        app.instances[0].pid = None;
        app.runtime = None;

        // Render Server stopped state cleanly
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| crate::v2::render_app(&app, frame))
            .unwrap();
        let text = buffer_text(terminal.backend());
        assert!(text.contains("Server"));

        // d/D/f do not panic or emit Core IPC when Core is not running; they show a calm toast
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        assert!(app.toast.as_ref().is_some_and(|t| !t.ok));
        assert!(rx.try_recv().is_err());

        handle_key(&mut app, KeyEvent::new(KeyCode::Char('D'), KeyModifiers::SHIFT));
        assert!(app.modal.is_none());
        assert!(rx.try_recv().is_err());

        handle_key(&mut app, KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));
        assert!(app.modal.is_none());
        assert!(rx.try_recv().is_err());
    }
}
