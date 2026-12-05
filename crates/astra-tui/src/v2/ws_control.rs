//! Workspace 1: Control (multi-instance lifecycle, throughput sparklines, egress/DNS telemetry, proxy groups & latency).
use crate::kit::TextInput;
use crate::v2::{
    action::{KeyOutcome, UiCommand, WorkspaceTab},
    i18n::{tr, Lang},
    state::AppState,
    theme::{
        display_width, format_bytes, format_duration, format_rate, pad_display, truncate_display,
        Theme,
    },
};
use astra_model::{
    runtime::{ChainPath, DnsResolverStatus, EgressStatus, Group, Member, Snapshot},
    CoreKind,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Sparkline, Wrap},
    Frame,
};
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FocusPane {
    Instances,
    #[default]
    Groups,
    Nodes,
}

#[derive(Default)]
pub struct State {
    pub focused_pane: FocusPane,
    pub selected_instance: usize,
    pub selected_group: usize,
    pub selected_member: usize,
    pub group_scroll: usize,
    pub member_scroll: usize,
    pub filter_active: bool,
    pub filter: TextInput,
    pub chain_note_group: Option<String>,
}

const SHORTCUTS_FILTER_ZH: &[(&str, &str)] = &[
    ("输入", "筛选节点"),
    ("Enter", "应用"),
    ("Esc", "清除"),
];
const SHORTCUTS_FILTER_EN: &[(&str, &str)] = &[
    ("Type", "Filter"),
    ("Enter", "Apply"),
    ("Esc", "Clear"),
];

const SHORTCUTS_STOPPED_ZH: &[(&str, &str)] = &[
    ("x/Enter", "启动"),
    ("Tab", "切实例"),
    ("4", "配置"),
    ("5", "日志"),
];
const SHORTCUTS_STOPPED_EN: &[(&str, &str)] = &[
    ("x/Enter", "Start"),
    ("Tab", "Instance"),
    ("4", "Profiles"),
    ("5", "Logs"),
];

const SHORTCUTS_SERVER_ZH: &[(&str, &str)] = &[
    ("x", "启停"),
    ("r", "重载"),
    ("R", "重启"),
    ("Tab", "切实例"),
    ("5", "日志"),
];
const SHORTCUTS_SERVER_EN: &[(&str, &str)] = &[
    ("x", "Start/Stop"),
    ("r", "Reload"),
    ("R", "Restart"),
    ("Tab", "Instance"),
    ("5", "Logs"),
];

const SHORTCUTS_CORE_ZH: &[(&str, &str)] = &[
    ("Enter", "选节点"),
    ("u/p", "测速"),
    ("i", "出口IP"),
    ("/", "筛选"),
    ("x/r/R", "启停/重载/重启"),
    ("S", "订阅"),
    ("Tab", "切焦"),
];
const SHORTCUTS_CORE_EN: &[(&str, &str)] = &[
    ("Enter", "Select"),
    ("u/p", "Probe"),
    ("i", "ExitIP"),
    ("/", "Filter"),
    ("x/r/R", "Life"),
    ("S", "Subs"),
    ("Tab", "Pane"),
];

pub fn captures_text_input(app: &AppState) -> bool {
    app.control.filter_active
}

pub fn shortcuts(app: &AppState) -> &'static [(&'static str, &'static str)] {
    let is_en = app.lang == Lang::En;
    if app.control.filter_active {
        return if is_en {
            SHORTCUTS_FILTER_EN
        } else {
            SHORTCUTS_FILTER_ZH
        };
    }
    if app.active_kind() == Some(CoreKind::Server) {
        return if is_en {
            SHORTCUTS_SERVER_EN
        } else {
            SHORTCUTS_SERVER_ZH
        };
    }
    if !is_core_runtime_online(app) {
        return if is_en {
            SHORTCUTS_STOPPED_EN
        } else {
            SHORTCUTS_STOPPED_ZH
        };
    }
    if is_en {
        SHORTCUTS_CORE_EN
    } else {
        SHORTCUTS_CORE_ZH
    }
}

fn is_core_runtime_online(app: &AppState) -> bool {
    if app.active_kind() == Some(CoreKind::Server) {
        return false;
    }
    if app.instances.is_empty() {
        return app.core_online && app.snapshot().is_some();
    }
    app.is_core_running() && app.snapshot().is_some()
}

fn effective_scroll(selected: usize, stored_scroll: usize, view_rows: usize, total: usize) -> usize {
    if view_rows == 0 || total == 0 {
        return 0;
    }
    let sel = selected.min(total.saturating_sub(1));
    let mut scroll = stored_scroll.min(total.saturating_sub(view_rows));
    if sel < scroll {
        scroll = sel;
    } else if sel >= scroll.saturating_add(view_rows) {
        scroll = sel.saturating_add(1).saturating_sub(view_rows);
    }
    scroll
}

fn filtered_members<'a>(group: &'a Group, query: &str) -> Vec<(usize, &'a Member)> {
    let q = query.trim().to_ascii_lowercase();
    group
        .members
        .iter()
        .enumerate()
        .filter(|(_, m)| q.is_empty() || m.name.to_ascii_lowercase().contains(&q))
        .collect()
}

fn current_group(app: &AppState) -> Option<&Group> {
    let snap = app.snapshot()?;
    if snap.groups.is_empty() {
        return None;
    }
    let idx = app
        .control
        .selected_group
        .min(snap.groups.len().saturating_sub(1));
    snap.groups.get(idx)
}

fn chain_preview_for<'a>(app: &'a AppState, group: &str) -> Option<&'a ChainPath> {
    app.telemetry()
        .and_then(|tel| tel.chains.as_deref())
        .and_then(|c| c.previews.get(group))
}

fn group_has_custom_chain(app: &AppState, group: &Group) -> bool {
    if group.mode.eq_ignore_ascii_case("relay") {
        return true;
    }
    chain_preview_for(app, &group.name).is_some_and(|p| {
        p.hops.len() > 1 || p.status.eq_ignore_ascii_case("custom") || p.issue.is_some()
    })
}

fn show_chain_banner(app: &AppState, group: &Group) -> bool {
    group_has_custom_chain(app, group)
        || app.control.chain_note_group.as_deref() == Some(group.name.as_str())
}

fn activate_instance(app: &mut AppState, idx: usize) {
    let Some(row) = app.instances.get(idx) else {
        return;
    };
    let name = row.instance.name.clone();
    app.control.selected_instance = idx;
    if app.active_instance.as_deref() != Some(name.as_str()) {
        app.active_instance = Some(name.clone());
        app.runtime = None;
        app.core_online = false;
        app.core_error = None;
        app.last_exit_probe = None;
        app.up_history.clear();
        app.down_history.clear();
        app.prev_upload_bytes = None;
        app.prev_download_bytes = None;
        app.up_bps = 0;
        app.down_bps = 0;
        app.prev_proxy_upload_bytes = None;
        app.prev_proxy_download_bytes = None;
        app.proxy_up_bps = 0;
        app.proxy_down_bps = 0;
        app.last_sample_instant = None;
        app.control.selected_group = 0;
        app.control.selected_member = 0;
        app.control.group_scroll = 0;
        app.control.member_scroll = 0;
        app.control.filter = TextInput::default();
        app.control.filter_active = false;
        app.control.chain_note_group = None;
        app.send(UiCommand::SelectInstance(name));
    }
}

fn cycle_instance(app: &mut AppState, forward: bool) {
    let len = app.instances.len();
    if len == 0 {
        return;
    }
    let cur = app
        .active_instance
        .as_deref()
        .and_then(|name| app.instances.iter().position(|r| r.instance.name == name))
        .unwrap_or(app.control.selected_instance.min(len.saturating_sub(1)));
    let next = if forward {
        (cur + 1) % len
    } else {
        (cur + len - 1) % len
    };
    activate_instance(app, next);
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ClickTarget {
    SelectInstance(usize),
    ToggleStartStop,
    ReloadInstance,
    RestartInstance,
    UpdateSubscriptions,
    OpenProfiles,
    OpenLogs,
    FocusInstances,
    FocusGroups,
    FocusNodes,
    SelectGroup(usize),
    SelectMember(usize),
    TestGroup,
    ExitProbe,
    ToggleFilter,
    ResetChain,
}

#[derive(Clone, Debug)]
struct Hitbox {
    rect: Rect,
    target: ClickTarget,
}

#[derive(Default)]
struct LayoutGeometry {
    top_area: Rect,
    instances_card: Option<Rect>,
    throughput_card: Option<Rect>,
    telemetry_area: Option<Rect>,
    body_area: Rect,
    groups_pane: Option<Rect>,
    groups_list: Option<Rect>,
    nodes_pane: Option<Rect>,
    nodes_list: Option<Rect>,
    hitboxes: Vec<Hitbox>,
}

fn contains(rect: Rect, col: u16, row: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

fn compute_geometry(app: &AppState, area: Rect) -> LayoutGeometry {
    let mut geom = LayoutGeometry::default();
    if area.width < 12 || area.height < 4 {
        return geom;
    }

    let show_telemetry = area.height >= 16 && is_core_runtime_online(app);
    let top_height = if area.height < 12 {
        3
    } else if area.height < 16 {
        4
    } else {
        5
    };

    let vert = if show_telemetry {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(top_height),
                Constraint::Length(3),
                Constraint::Min(4),
            ])
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(top_height), Constraint::Min(3)])
            .split(area)
    };

    geom.top_area = vert[0];
    if show_telemetry {
        geom.telemetry_area = Some(vert[1]);
        geom.body_area = vert[2];
    } else {
        geom.body_area = vert[1];
    }

    if geom.top_area.height >= 5 && geom.top_area.width >= 68 {
        let top_cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
            .split(geom.top_area);
        geom.instances_card = Some(top_cols[0]);
        geom.throughput_card = Some(top_cols[1]);
    } else {
        geom.instances_card = Some(geom.top_area);
    }

    if let Some(inst_rect) = geom.instances_card {
        collect_instances_hitboxes(app, inst_rect, &mut geom.hitboxes);
    }

    if let Some(tel_rect) = geom.telemetry_area {
        collect_telemetry_hitboxes(app, tel_rect, &mut geom.hitboxes);
    }

    if is_core_runtime_online(app) {
        if let Some(snap) = app.snapshot() {
            collect_master_detail_geometry(app, snap, &mut geom);
        }
    } else {
        collect_non_core_body_hitboxes(app, geom.body_area, &mut geom.hitboxes);
    }

    if let Some(inst_rect) = geom.instances_card {
        geom.hitboxes.push(Hitbox {
            rect: inst_rect,
            target: ClickTarget::FocusInstances,
        });
    }
    if let Some(gp) = geom.groups_pane {
        geom.hitboxes.push(Hitbox {
            rect: gp,
            target: ClickTarget::FocusGroups,
        });
    }
    if let Some(np) = geom.nodes_pane {
        geom.hitboxes.push(Hitbox {
            rect: np,
            target: ClickTarget::FocusNodes,
        });
    }

    geom
}

fn instance_chip_label(app: &AppState, idx: usize, row: &crate::client::protocol::Row) -> String {
    let dot = if row.pid.is_some() { "●" } else { "○" };
    let kind = match row.instance.kind {
        CoreKind::Core => "C",
        CoreKind::Server => "S",
    };
    let active = app.active_instance.as_deref() == Some(row.instance.name.as_str());
    let focused_cur = app.control.focused_pane == FocusPane::Instances
        && app
            .control
            .selected_instance
            .min(app.instances.len().saturating_sub(1))
            == idx;
    let marker = if focused_cur {
        "▸"
    } else if active {
        "•"
    } else {
        " "
    };
    format!(
        "{marker}{dot} {}[{kind}]",
        truncate_display(&row.instance.name, 12)
    )
}

fn collect_instances_hitboxes(app: &AppState, card: Rect, hitboxes: &mut Vec<Hitbox>) {
    if card.width < 6 || card.height < 3 {
        return;
    }
    let inner = Rect::new(
        card.x.saturating_add(1),
        card.y.saturating_add(1),
        card.width.saturating_sub(2),
        card.height.saturating_sub(2),
    );
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    // Row 0: Instance chips
    let mut x = inner.x;
    let max_x = inner.x.saturating_add(inner.width);
    let sel_idx = if app.control.focused_pane == FocusPane::Instances {
        app.control
            .selected_instance
            .min(app.instances.len().saturating_sub(1))
    } else {
        app.active_instance
            .as_deref()
            .and_then(|name| app.instances.iter().position(|r| r.instance.name == name))
            .unwrap_or(0)
    };
    let start_idx = instance_chip_start(app, sel_idx, inner.width as usize);
    if start_idx > 0 {
        x = x.saturating_add(2);
    }
    for (idx, row) in app.instances.iter().enumerate().skip(start_idx) {
        let label = format!(" {} ", instance_chip_label(app, idx, row));
        let w = display_width(&label) as u16;
        if x.saturating_add(w) > max_x {
            break;
        }
        hitboxes.push(Hitbox {
            rect: Rect::new(x, inner.y, w, 1),
            target: ClickTarget::SelectInstance(idx),
        });
        x = x.saturating_add(w).saturating_add(1);
    }

    // Bottom inner row: quick lifecycle action pills (when height >= 3 inner rows)
    if inner.height >= 3 {
        let action_y = inner.y.saturating_add(2);
        let mut ax = inner.x;
        let max_ax = inner.x.saturating_add(inner.width);
        let l = app.lang;
        if app.instances.is_empty() {
            let label = tr(l, " [4] 新建或导入实例 ", " [4] Open Profiles ");
            let w = (display_width(label) as u16).min(inner.width);
            if w > 0 {
                hitboxes.push(Hitbox {
                    rect: Rect::new(ax, action_y, w, 1),
                    target: ClickTarget::OpenProfiles,
                });
            }
        } else {
            let start_stop = if app.is_running() {
                tr(l, " [x] 停止 ", " [x] Stop ")
            } else {
                tr(l, " [x] 启动 ", " [x] Start ")
            };
            let reload = tr(l, " [r] 重载 ", " [r] Reload ");
            let restart = tr(l, " [R] 重启 ", " [R] Restart ");
            let subs = tr(l, " [S] 订阅 ", " [S] Subs ");
            let mut pills = vec![
                (start_stop, ClickTarget::ToggleStartStop),
                (reload, ClickTarget::ReloadInstance),
                (restart, ClickTarget::RestartInstance),
            ];
            if app.active_kind() != Some(CoreKind::Server) {
                pills.push((subs, ClickTarget::UpdateSubscriptions));
            }
            for (label, target) in pills {
                let w = display_width(label) as u16;
                if ax.saturating_add(w) > max_ax {
                    break;
                }
                hitboxes.push(Hitbox {
                    rect: Rect::new(ax, action_y, w, 1),
                    target,
                });
                ax = ax.saturating_add(w).saturating_add(1);
            }
        }
    }
}

fn instance_chip_start(app: &AppState, focus_idx: usize, avail_w: usize) -> usize {
    if app.instances.is_empty() || avail_w == 0 {
        return 0;
    }
    let widths: Vec<usize> = app
        .instances
        .iter()
        .enumerate()
        .map(|(i, r)| display_width(&instance_chip_label(app, i, r)) + 3)
        .collect();
    let total: usize = widths.iter().sum();
    if total <= avail_w {
        return 0;
    }
    let target = focus_idx.min(widths.len().saturating_sub(1));
    let mut start = 0;
    while start < target {
        let slice_w: usize =
            widths[start..=target].iter().sum::<usize>() + if start > 0 { 2 } else { 0 };
        if slice_w <= avail_w {
            break;
        }
        start += 1;
    }
    start
}

fn collect_telemetry_hitboxes(app: &AppState, rect: Rect, hitboxes: &mut Vec<Hitbox>) {
    if rect.width < 12 || rect.height < 3 {
        return;
    }
    let inner = Rect::new(
        rect.x.saturating_add(1),
        rect.y.saturating_add(1),
        rect.width.saturating_sub(2),
        1,
    );
    let chips = build_telemetry_chips(app, inner);
    if chips.pr_w > 0 {
        hitboxes.push(Hitbox {
            rect: Rect::new(chips.pr_x, inner.y, chips.pr_w, 1),
            target: ClickTarget::ExitProbe,
        });
    }
}

struct TelemetryChips {
    eg_lbl: &'static str,
    eg_val: String,
    dns_lbl: &'static str,
    dns_val: String,
    dns_on: bool,
    pr_lbl: &'static str,
    pr_val: String,
    pr_style: Style,
    pr_x: u16,
    pr_w: u16,
}

fn allocate_three_widths(avail: usize, needs: [usize; 3], mins: [usize; 3]) -> [usize; 3] {
    let total_need: usize = needs.iter().sum();
    if total_need <= avail {
        return needs;
    }
    let min_sum: usize = mins.iter().sum();
    if avail <= min_sum {
        // Scale down proportionally when super tight
        let mut out = [
            avail * mins[0] / min_sum.max(1),
            avail * mins[1] / min_sum.max(1),
            0,
        ];
        out[2] = avail.saturating_sub(out[0] + out[1]);
        return out;
    }
    // Start from minimums capped by need, then distribute surplus prioritizing Probe -> DNS -> Egress.
    let mut out = [
        mins[0].min(needs[0]),
        mins[1].min(needs[1]),
        mins[2].min(needs[2]),
    ];
    let mut rem = avail.saturating_sub(out.iter().sum());
    for idx in [2usize, 1, 0] {
        let want = needs[idx].saturating_sub(out[idx]);
        let give = want.min(rem);
        out[idx] += give;
        rem -= give;
    }
    out
}

fn build_telemetry_chips(app: &AppState, inner: Rect) -> TelemetryChips {
    let t = &app.theme;
    let l = app.lang;

    let egress_raw = format_egress_summary(app.telemetry().and_then(|tel| tel.egress.as_deref()), l);
    let (dns_raw, dns_on) = format_dns_summary(
        app.telemetry().and_then(|tel| tel.dns_resolver.as_deref()),
        l,
    );
    let (probe_raw, pr_style) = match &app.last_exit_probe {
        Some(p) => {
            if let Some(err) = &p.error {
                (format!("{} ! {err}", p.outbound), t.danger_style())
            } else {
                let ms = p.connect_ms.unwrap_or(p.elapsed_ms);
                let ip = p.ip.as_deref().unwrap_or("-");
                (
                    format!("{} {ms}ms {ip}", p.outbound),
                    t.latency_style(p.connect_ms.or(Some(p.elapsed_ms)), Some(true)),
                )
            }
        }
        None => (
            tr(l, "按 i 测出口IP", "press i to probe").to_owned(),
            t.muted_style(),
        ),
    };

    let eg_lbl = tr(l, "出口 ", "Egress ");
    let dns_lbl = "DNS ";
    let pr_lbl = tr(l, "探测 ", "Exit ");

    let total = inner.width as usize;
    if total < 24 {
        return TelemetryChips {
            eg_lbl,
            eg_val: String::new(),
            dns_lbl,
            dns_val: String::new(),
            dns_on,
            pr_lbl,
            pr_val: truncate_display(&probe_raw, total.saturating_sub(display_width(pr_lbl))),
            pr_style,
            pr_x: inner.x,
            pr_w: inner.width,
        };
    }

    let sep = 6usize; // two " │ "
    let content_avail = total.saturating_sub(sep);
    let needs = [
        display_width(eg_lbl) + display_width(&egress_raw),
        display_width(dns_lbl) + display_width(&dns_raw),
        display_width(pr_lbl) + display_width(&probe_raw),
    ];
    let mins = [16, 15, 24];
    let widths = allocate_three_widths(content_avail, needs, mins);

    let eg_val = truncate_display(
        &egress_raw,
        widths[0].saturating_sub(display_width(eg_lbl)),
    );
    let dns_val = truncate_display(
        &dns_raw,
        widths[1].saturating_sub(display_width(dns_lbl)),
    );
    let pr_val = truncate_display(
        &probe_raw,
        widths[2].saturating_sub(display_width(pr_lbl)),
    );
    let pr_x = inner
        .x
        .saturating_add((widths[0] + widths[1] + sep) as u16);
    let pr_w = (inner.width as usize)
        .saturating_sub(widths[0] + widths[1] + sep) as u16;

    TelemetryChips {
        eg_lbl,
        eg_val,
        dns_lbl,
        dns_val,
        dns_on,
        pr_lbl,
        pr_val,
        pr_style,
        pr_x,
        pr_w,
    }
}

fn collect_non_core_body_hitboxes(app: &AppState, body: Rect, hitboxes: &mut Vec<Hitbox>) {
    if body.width < 16 || body.height < 6 {
        return;
    }
    let inner = Rect::new(
        body.x.saturating_add(2),
        body.y.saturating_add(1),
        body.width.saturating_sub(4),
        body.height.saturating_sub(2),
    );
    if inner.height < 4 {
        return;
    }
    let l = app.lang;
    let action_y = inner.y.saturating_add(inner.height.saturating_sub(1));
    let mut x = inner.x;
    let max_x = inner.x.saturating_add(inner.width);

    if app.instances.is_empty() {
        let btn = tr(l, " [4] 前往「配置 Profiles」 ", " [4] Open Profiles ");
        let w = (display_width(btn) as u16).min(inner.width);
        if w > 0 {
            hitboxes.push(Hitbox {
                rect: Rect::new(x, action_y, w, 1),
                target: ClickTarget::OpenProfiles,
            });
        }
        return;
    }

    let is_server = app.active_kind() == Some(CoreKind::Server);
    let start_label = if app.is_running() {
        tr(l, " [x] 停止实例 ", " [x] Stop ")
    } else {
        tr(l, " [x / Enter] 启动实例 ", " [x / Enter] Start ")
    };
    let mut buttons: Vec<(&str, ClickTarget)> = vec![(start_label, ClickTarget::ToggleStartStop)];
    if app.is_running() {
        buttons.push((tr(l, " [r] 重载 ", " [r] Reload "), ClickTarget::ReloadInstance));
        buttons.push((tr(l, " [R] 重启 ", " [R] Restart "), ClickTarget::RestartInstance));
    }
    if is_server {
        buttons.push((tr(l, " [5] 日志 ", " [5] Logs "), ClickTarget::OpenLogs));
        buttons.push((tr(l, " [4] 配置 ", " [4] Profiles "), ClickTarget::OpenProfiles));
    } else {
        buttons.push((tr(l, " [4] 配置 ", " [4] Profiles "), ClickTarget::OpenProfiles));
        buttons.push((tr(l, " [5] 日志 ", " [5] Logs "), ClickTarget::OpenLogs));
    }
    for (label, target) in buttons {
        let w = display_width(label) as u16;
        if x.saturating_add(w) > max_x {
            break;
        }
        hitboxes.push(Hitbox {
            rect: Rect::new(x, action_y, w, 1),
            target,
        });
        x = x.saturating_add(w).saturating_add(2);
    }
}

fn collect_master_detail_geometry(app: &AppState, snap: &Snapshot, geom: &mut LayoutGeometry) {
    let body = geom.body_area;
    if body.width < 12 || body.height < 4 {
        return;
    }

    let (groups_rect, nodes_rect) = if body.width >= 60 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(36), Constraint::Percentage(64)])
            .split(body);
        (cols[0], cols[1])
    } else if body.height >= 10 {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
            .split(body);
        (rows[0], rows[1])
    } else if app.control.focused_pane == FocusPane::Nodes {
        (Rect::default(), body)
    } else {
        (body, Rect::default())
    };

    if groups_rect.width >= 6 && groups_rect.height >= 3 {
        geom.groups_pane = Some(groups_rect);
        let list_rect = Rect::new(
            groups_rect.x.saturating_add(1),
            groups_rect.y.saturating_add(1),
            groups_rect.width.saturating_sub(2),
            groups_rect.height.saturating_sub(2),
        );
        geom.groups_list = Some(list_rect);
        if !snap.groups.is_empty() && list_rect.height > 0 {
            let sel = app
                .control
                .selected_group
                .min(snap.groups.len().saturating_sub(1));
            let scroll = effective_scroll(
                sel,
                app.control.group_scroll,
                list_rect.height as usize,
                snap.groups.len(),
            );
            for row_offset in 0..(list_rect.height as usize) {
                let g_idx = scroll + row_offset;
                if g_idx >= snap.groups.len() {
                    break;
                }
                geom.hitboxes.push(Hitbox {
                    rect: Rect::new(
                        list_rect.x,
                        list_rect.y.saturating_add(row_offset as u16),
                        list_rect.width,
                        1,
                    ),
                    target: ClickTarget::SelectGroup(g_idx),
                });
            }
        }
    }

    if nodes_rect.width >= 8 && nodes_rect.height >= 3 {
        geom.nodes_pane = Some(nodes_rect);
        let inner = Rect::new(
            nodes_rect.x.saturating_add(1),
            nodes_rect.y.saturating_add(1),
            nodes_rect.width.saturating_sub(2),
            nodes_rect.height.saturating_sub(2),
        );
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let group = current_group(app);
        let has_chain = group.is_some_and(|g| show_chain_banner(app, g));
        let toolbar_h: u16 = if inner.height >= 3 { 1 } else { 0 };
        let chain_h: u16 = if has_chain && inner.height >= 5 { 1 } else { 0 };
        let header_h: u16 = if inner.height >= 2 + toolbar_h + chain_h {
            1
        } else {
            0
        };
        let header_offset = toolbar_h.saturating_add(chain_h).saturating_add(header_h);
        let list_rect = Rect::new(
            inner.x,
            inner.y.saturating_add(header_offset),
            inner.width,
            inner.height.saturating_sub(header_offset),
        );
        geom.nodes_list = Some(list_rect);

        if toolbar_h == 1 {
            collect_nodes_toolbar_hitboxes(app, group, Rect::new(inner.x, inner.y, inner.width, 1), &mut geom.hitboxes);
        }

        if let Some(g) = group {
            let visible = filtered_members(g, &app.control.filter.text);
            if !visible.is_empty() && list_rect.height > 0 {
                let sel = app
                    .control
                    .selected_member
                    .min(visible.len().saturating_sub(1));
                let scroll = effective_scroll(
                    sel,
                    app.control.member_scroll,
                    list_rect.height as usize,
                    visible.len(),
                );
                for row_offset in 0..(list_rect.height as usize) {
                    let m_idx = scroll + row_offset;
                    if m_idx >= visible.len() {
                        break;
                    }
                    geom.hitboxes.push(Hitbox {
                        rect: Rect::new(
                            list_rect.x,
                            list_rect.y.saturating_add(row_offset as u16),
                            list_rect.width,
                            1,
                        ),
                        target: ClickTarget::SelectMember(m_idx),
                    });
                }
            }
        }
    }
}

fn collect_nodes_toolbar_hitboxes(
    app: &AppState,
    group: Option<&Group>,
    bar: Rect,
    hitboxes: &mut Vec<Hitbox>,
) {
    if app.control.filter_active {
        return;
    }
    let l = app.lang;
    let mut x = bar.x;
    let max_x = bar.x.saturating_add(bar.width);
    let filter_btn = if app.control.filter.text.is_empty() {
        tr(l, " [/] 筛选 ", " [/] Filter ")
    } else {
        tr(l, " [/] 改筛选 ", " [/] Edit Filter ")
    };
    let mut items: Vec<(&str, ClickTarget)> = vec![
        (filter_btn, ClickTarget::ToggleFilter),
        (tr(l, " [u/p] 测速 ", " [u/p] Probe "), ClickTarget::TestGroup),
        (tr(l, " [i] 出口IP ", " [i] ExitIP "), ClickTarget::ExitProbe),
    ];
    if group.is_some_and(|g| group_has_custom_chain(app, g)) {
        items.push((tr(l, " [c] 重置链 ", " [c] ResetChain "), ClickTarget::ResetChain));
    }
    for (label, target) in items {
        let w = display_width(label) as u16;
        if x.saturating_add(w) > max_x {
            break;
        }
        hitboxes.push(Hitbox {
            rect: Rect::new(x, bar.y, w, 1),
            target,
        });
        x = x.saturating_add(w).saturating_add(1);
    }
}

pub fn render(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    if area.width < 12 || area.height < 4 {
        return;
    }
    let geom = compute_geometry(app, area);

    if let (Some(inst_rect), Some(rate_rect)) = (geom.instances_card, geom.throughput_card) {
        render_instances_card(app, frame, inst_rect);
        render_throughput_card(app, frame, rate_rect);
    } else if let Some(inst_rect) = geom.instances_card {
        render_compact_top_card(app, frame, inst_rect);
    }

    if let Some(tel_rect) = geom.telemetry_area {
        render_telemetry_ribbon(app, frame, tel_rect);
    }

    if app.instances.is_empty() && !(app.core_online && app.snapshot().is_some()) {
        render_empty_state(app, frame, geom.body_area);
    } else if app.active_kind() == Some(CoreKind::Server) {
        render_server_state(app, frame, geom.body_area);
    } else if !app.is_running() && !(app.instances.is_empty() && app.core_online) {
        render_stopped_core_state(app, frame, geom.body_area);
    } else if app.snapshot().is_none() {
        render_syncing_core_state(app, frame, geom.body_area);
    } else {
        if let Some(gp) = geom.groups_pane {
            render_groups_pane(app, frame, gp);
        }
        if let Some(np) = geom.nodes_pane {
            render_nodes_pane(app, frame, np);
        }
    }
}

fn render_instances_card(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    let t = &app.theme;
    let l = app.lang;
    let focused = app.control.focused_pane == FocusPane::Instances;
    let title = format!(
        " {} ({}) ",
        tr(l, "实例与控制", "Instances & Control"),
        app.instances.len()
    );
    let block = t.panel_block(title, focused);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    // Row 0: Clickable instance chips
    let mut chip_spans: Vec<Span<'static>> = Vec::new();
    if app.instances.is_empty() {
        chip_spans.push(Span::styled(
            truncate_display(
                tr(l, "暂无已配置实例", "No instances configured"),
                inner.width as usize,
            ),
            t.muted_style(),
        ));
    } else {
        let sel_idx = if focused {
            app.control
                .selected_instance
                .min(app.instances.len().saturating_sub(1))
        } else {
            app.active_instance
                .as_deref()
                .and_then(|name| app.instances.iter().position(|r| r.instance.name == name))
                .unwrap_or(0)
        };
        let start = instance_chip_start(app, sel_idx, inner.width as usize);
        let mut used = 0usize;
        if start > 0 {
            chip_spans.push(Span::styled("‹ ", t.muted_style()));
            used += 2;
        }
        for (idx, row) in app.instances.iter().enumerate().skip(start) {
            let label = format!(" {} ", instance_chip_label(app, idx, row));
            let w = display_width(&label);
            if used + w > inner.width as usize {
                if used < inner.width as usize {
                    chip_spans.push(Span::styled("›", t.muted_style()));
                }
                break;
            }
            let active = app.active_instance.as_deref() == Some(row.instance.name.as_str());
            let cursor_on = focused
                && app
                    .control
                    .selected_instance
                    .min(app.instances.len().saturating_sub(1))
                    == idx;
            let style = if cursor_on {
                t.selection_style()
            } else if active {
                if row.pid.is_some() {
                    t.badge_running()
                } else {
                    t.pill_style(true)
                }
            } else {
                t.surface_alt_style()
            };
            chip_spans.push(Span::styled(label, style));
            used += w;
            if used + 1 <= inner.width as usize {
                chip_spans.push(Span::raw(" "));
                used += 1;
            }
        }
    }
    frame.render_widget(
        Paragraph::new(Line::from(chip_spans)),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );

    // Row 1: Active instance status, kind, PID, uptime
    if inner.height >= 2 {
        let row1 = Rect::new(inner.x, inner.y.saturating_add(1), inner.width, 1);
        let info_line = build_instance_meta_line(app, inner.width as usize);
        frame.render_widget(Paragraph::new(info_line), row1);
    }

    // Row 2: Quick lifecycle action pills
    if inner.height >= 3 {
        let row2 = Rect::new(inner.x, inner.y.saturating_add(2), inner.width, 1);
        let actions_line = build_instance_actions_line(app, inner.width as usize);
        frame.render_widget(Paragraph::new(actions_line), row2);
    }
}

fn build_instance_meta_line(app: &AppState, max_cols: usize) -> Line<'static> {
    let t = &app.theme;
    let l = app.lang;
    let Some(row) = app.active_instance_ref() else {
        return Line::styled(
            truncate_display(
                tr(l, "按 4 前往配置创建实例", "Press 4 to create an instance"),
                max_cols,
            ),
            t.muted_style(),
        );
    };
    let kind_str = match row.instance.kind {
        CoreKind::Core => "Core",
        CoreKind::Server => "Server",
    };
    let running = row.pid.is_some();
    let badge = if running {
        tr(l, "● 运行中", "● Running")
    } else {
        tr(l, "○ 已停止", "○ Stopped")
    };
    let badge_style = if running {
        t.success_style()
    } else {
        t.muted_style()
    };

    let mut meta_parts = vec![kind_str.to_owned()];
    if let Some(pid) = row.pid {
        meta_parts.push(format!("PID {pid}"));
        meta_parts.push(format_duration(row.uptime));
    }
    if row.instance.kind == CoreKind::Core {
        if let Some(snap) = app.snapshot() {
            meta_parts.push(format!(
                "{} {}",
                snap.groups.len(),
                tr(l, "组", "grp")
            ));
        } else if let Some(d) = app.active_details() {
            meta_parts.push(format!(
                "{} {}",
                d.rules,
                tr(l, "规则", "rules")
            ));
        }
    }
    let meta = format!(" · {}", meta_parts.join(" · "));
    let badge_w = display_width(badge);
    let rem = max_cols.saturating_sub(badge_w);
    Line::from(vec![
        Span::styled(truncate_display(badge, max_cols), badge_style),
        Span::styled(truncate_display(&meta, rem), t.text_style()),
    ])
}

fn build_instance_actions_line(app: &AppState, max_cols: usize) -> Line<'static> {
    let t = &app.theme;
    let l = app.lang;
    if app.instances.is_empty() {
        return Line::styled(
            truncate_display(
                tr(l, " [4] 新建或导入实例 ", " [4] Open Profiles "),
                max_cols,
            ),
            t.pill_style(true),
        );
    }

    let start_stop = if app.is_running() {
        (tr(l, " [x] 停止 ", " [x] Stop "), t.warning_style())
    } else {
        (tr(l, " [x] 启动 ", " [x] Start "), t.success_style())
    };
    let mut pills = vec![
        start_stop,
        (tr(l, " [r] 重载 ", " [r] Reload "), t.surface_alt_style()),
        (tr(l, " [R] 重启 ", " [R] Restart "), t.surface_alt_style()),
    ];
    if app.active_kind() != Some(CoreKind::Server) {
        pills.push((tr(l, " [S] 订阅 ", " [S] Subs "), t.surface_alt_style()));
    }

    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut used = 0usize;
    for (label, style) in pills {
        let w = display_width(label);
        if used + w > max_cols {
            break;
        }
        spans.push(Span::styled(label, style));
        used += w;
        if used + 1 <= max_cols {
            spans.push(Span::raw(" "));
            used += 1;
        }
    }
    Line::from(spans)
}

fn render_throughput_card(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    let t = &app.theme;
    let l = app.lang;
    let block = t.panel_block(format!(" {} ", tr(l, "实时吞吐", "Throughput")), false);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let (total_up, total_down) = total_bytes_pair(app);
    render_sparkline_row(
        frame,
        Rect::new(inner.x, inner.y, inner.width, 1),
        "↓ ",
        app.down_bps,
        total_down,
        &app.down_history,
        t.accent_style(),
        t.accent,
        t,
    );

    if inner.height >= 2 {
        render_sparkline_row(
            frame,
            Rect::new(inner.x, inner.y.saturating_add(1), inner.width, 1),
            "↑ ",
            app.up_bps,
            total_up,
            &app.up_history,
            t.success_style(),
            t.success,
            t,
        );
    }

    if inner.height >= 3 {
        let row2 = Rect::new(inner.x, inner.y.saturating_add(2), inner.width, 1);
        let summary = build_throughput_summary(app, inner.width as usize);
        frame.render_widget(Paragraph::new(summary), row2);
    }
}

fn total_bytes_pair(app: &AppState) -> (u64, u64) {
    if let Some(snap) = app.snapshot() {
        return (snap.upload, snap.download);
    }
    let mon_up = app
        .monitor_snapshot
        .as_ref()
        .and_then(|m| m.upload_bytes.as_deref())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let mon_down = app
        .monitor_snapshot
        .as_ref()
        .and_then(|m| m.download_bytes.as_deref())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    (mon_up, mon_down)
}

#[allow(clippy::too_many_arguments)]
fn render_sparkline_row(
    frame: &mut Frame<'_>,
    area: Rect,
    arrow: &str,
    rate_bps: u64,
    total_bytes: u64,
    history: &VecDeque<u64>,
    arrow_style: Style,
    spark_color: ratatui::style::Color,
    t: &Theme,
) {
    if area.width < 6 || area.height == 0 {
        return;
    }
    let rate_str = pad_display(&format_rate(rate_bps), 11);
    let left_text = format!("{arrow}{rate_str}");
    let left_w = display_width(&left_text) as u16;

    let total_str = format!(" ∑ {}", format_bytes(total_bytes));
    let total_w = display_width(&total_str) as u16;
    let show_total = area.width >= left_w.saturating_add(total_w).saturating_add(6);

    let spark_w = if show_total {
        area.width.saturating_sub(left_w.saturating_add(total_w))
    } else {
        area.width.saturating_sub(left_w)
    };

    let left_rect = Rect::new(area.x, area.y, left_w.min(area.width), 1);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(arrow, arrow_style),
            Span::styled(truncate_display(&rate_str, left_rect.width.saturating_sub(2) as usize), t.text_style()),
        ])),
        left_rect,
    );

    let spark_x = area.x.saturating_add(left_rect.width);
    if spark_w >= 4 {
        let spark_rect = Rect::new(spark_x, area.y, spark_w, 1);
        let take_n = spark_w as usize;
        let skip = history.len().saturating_sub(take_n);
        let data: Vec<u64> = history.iter().skip(skip).copied().collect();
        if data.is_empty() {
            let line = "·".repeat(spark_w as usize);
            frame.render_widget(Paragraph::new(Line::styled(line, t.muted_style())), spark_rect);
        } else {
            let max = data.iter().copied().max().unwrap_or(1).max(1);
            let spark_style = if t.is_mono() {
                Style::default()
            } else {
                Style::default().fg(spark_color).bg(t.surface)
            };
            let widget = Sparkline::default()
                .data(&data)
                .max(max)
                .style(spark_style);
            frame.render_widget(widget, spark_rect);
        }
    }

    if show_total {
        let tot_x = spark_x.saturating_add(spark_w);
        let tot_rect = Rect::new(tot_x, area.y, area.width.saturating_sub(left_rect.width + spark_w), 1);
        frame.render_widget(
            Paragraph::new(Line::styled(
                truncate_display(&total_str, tot_rect.width as usize),
                t.muted_style(),
            )),
            tot_rect,
        );
    }
}

fn build_throughput_summary(app: &AppState, max_cols: usize) -> Line<'static> {
    let t = &app.theme;
    let l = app.lang;
    if let Some(snap) = app.snapshot() {
        let text = format!(
            "{} ↓{} ↑{} · {} {}/{}",
            tr(l, "代理", "Proxy"),
            format_rate(app.proxy_down_bps),
            format_rate(app.proxy_up_bps),
            tr(l, "连接", "Conn"),
            snap.active,
            snap.total
        );
        return Line::styled(truncate_display(&text, max_cols), t.muted_style());
    }
    if app.active_kind() == Some(CoreKind::Server) && app.is_running() {
        if let Some(mon) = &app.monitor_snapshot {
            let cpu = mon
                .cpu_percent
                .map_or_else(|| "-".into(), |c| format!("{c:.1}%"));
            let mem = mon
                .memory_bytes
                .as_deref()
                .and_then(|s| s.parse::<u64>().ok())
                .map_or_else(|| "-".into(), format_bytes);
            let text = format!("CPU {cpu} · RAM {mem}");
            return Line::styled(truncate_display(&text, max_cols), t.muted_style());
        }
        return Line::styled(
            truncate_display(tr(l, "服务端运行中 · 按 5 查看日志", "Server running · press 5 for logs"), max_cols),
            t.muted_style(),
        );
    }
    Line::styled(
        truncate_display(
            tr(l, "待机中 · 启动核心后显示实时流量", "Standby · start core for live traffic"),
            max_cols,
        ),
        t.muted_style(),
    )
}

fn render_compact_top_card(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    let t = &app.theme;
    let l = app.lang;
    let focused = app.control.focused_pane == FocusPane::Instances;
    let block = t.panel_block(format!(" {} ", tr(l, "控制台", "Control")), focused);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let line0 = build_instance_meta_line(app, inner.width as usize);
    frame.render_widget(
        Paragraph::new(line0),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );
    if inner.height >= 2 {
        let text = format!(
            "↓{} ↑{} · [x] [r] [R]",
            format_rate(app.down_bps),
            format_rate(app.up_bps)
        );
        frame.render_widget(
            Paragraph::new(Line::styled(truncate_display(&text, inner.width as usize), t.muted_style())),
            Rect::new(inner.x, inner.y.saturating_add(1), inner.width, 1),
        );
    }
}

fn format_egress_summary(egress: Option<&EgressStatus>, lang: Lang) -> String {
    let Some(e) = egress else {
        return tr(lang, "默认", "auto").to_owned();
    };
    let iface = e
        .friendly_name
        .as_deref()
        .or(e.interface.as_deref())
        .or(e.configured_interface.as_deref());
    let gw = e.gateway.as_deref().or(e.gateway6.as_deref());
    let mut parts = vec![if e.mode.is_empty() {
        "auto".to_owned()
    } else {
        e.mode.clone()
    }];
    if let Some(ifn) = iface {
        parts.push(ifn.to_owned());
    }
    if let Some(g) = gw {
        parts.push(format!("gw {g}"));
    }
    parts.join(" · ")
}

fn format_dns_summary(dns: Option<&DnsResolverStatus>, lang: Lang) -> (String, bool) {
    let Some(d) = dns else {
        return (tr(lang, "默认", "Default").into(), false);
    };
    if !d.enabled {
        return (tr(lang, "关闭", "Off").into(), false);
    }
    let mut transports: Vec<&str> = Vec::new();
    for srv in d
        .proxy_nameserver
        .iter()
        .chain(d.fallback.iter())
        .chain(d.direct_nameserver.iter())
    {
        let tr_name = srv.transport.as_str();
        if !tr_name.is_empty() && tr_name != "Unknown" && !transports.contains(&tr_name) {
            transports.push(tr_name);
        }
    }
    let mut parts = Vec::new();
    if transports.is_empty() {
        parts.push(tr(lang, "启用", "On").to_owned());
    } else {
        parts.push(transports.into_iter().take(3).collect::<Vec<_>>().join("/"));
    }
    if d.fake_ip {
        parts.push("Fake-IP".into());
    }
    (parts.join(" · "), true)
}

fn render_telemetry_ribbon(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    let t = &app.theme;
    let l = app.lang;
    let block = t.panel_block(
        format!(" {} ", tr(l, "出口与解析状态", "Egress & DNS Telemetry")),
        false,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let chips = build_telemetry_chips(app, inner);
    if (inner.width as usize) < 24 {
        let single = format!("{}{}", chips.pr_lbl, chips.pr_val);
        frame.render_widget(
            Paragraph::new(Line::styled(
                truncate_display(&single, inner.width as usize),
                chips.pr_style,
            )),
            inner,
        );
        return;
    }

    let line = Line::from(vec![
        Span::styled(chips.eg_lbl, t.muted_style()),
        Span::styled(chips.eg_val, t.info_style()),
        Span::styled(" │ ", t.border_style(false)),
        Span::styled(chips.dns_lbl, t.muted_style()),
        Span::styled(
            chips.dns_val,
            if chips.dns_on {
                t.success_style()
            } else {
                t.muted_style()
            },
        ),
        Span::styled(" │ ", t.border_style(false)),
        Span::styled(chips.pr_lbl, t.muted_style()),
        Span::styled(chips.pr_val, chips.pr_style),
    ]);
    frame.render_widget(Paragraph::new(line), inner);
}

fn render_empty_state(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    let t = &app.theme;
    let l = app.lang;
    let block = t.panel_block(
        format!(" {} ", tr(l, "控制台 · 准备就绪", "Control · Ready")),
        true,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width < 4 || inner.height < 2 {
        return;
    }

    let pad = Rect::new(
        inner.x.saturating_add(1),
        inner.y,
        inner.width.saturating_sub(2),
        inner.height,
    );
    let mut lines = vec![
        Line::raw(""),
        Line::styled(
            truncate_display(
                tr(
                    l,
                    "当前还没有配置代理 (Core) 或服务端 (Server) 实例。",
                    "No proxy (Core) or server instances are configured yet.",
                ),
                pad.width as usize,
            ),
            t.text_style().add_modifier(Modifier::BOLD),
        ),
        Line::raw(""),
        Line::styled(
            truncate_display(
                tr(
                    l,
                    "• 按 4 前往「配置 Profiles」新建实例、绑定配置或导入订阅链接",
                    "• Press 4 to open Profiles to create an instance or import subscriptions",
                ),
                pad.width as usize,
            ),
            t.muted_style(),
        ),
        Line::styled(
            truncate_display(
                tr(
                    l,
                    "• 按 : 或 Ctrl+P 打开命令面板快速创建实例",
                    "• Press : or Ctrl+P to open the Command Palette",
                ),
                pad.width as usize,
            ),
            t.muted_style(),
        ),
    ];
    while lines.len() >= pad.height as usize {
        lines.pop();
    }
    if pad.height >= 2 {
        let body_h = pad.height.saturating_sub(1);
        frame.render_widget(
            Paragraph::new(lines).wrap(Wrap { trim: true }),
            Rect::new(pad.x, pad.y, pad.width, body_h),
        );
        let btn_y = pad.y.saturating_add(pad.height.saturating_sub(1));
        frame.render_widget(
            Paragraph::new(Line::styled(
                truncate_display(
                    tr(l, " [4] 前往「配置 Profiles」 ", " [4] Open Profiles "),
                    pad.width as usize,
                ),
                t.pill_style(true),
            )),
            Rect::new(pad.x, btn_y, pad.width, 1),
        );
    }
}

fn render_server_state(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    let t = &app.theme;
    let l = app.lang;
    let name = app.active_instance_name().unwrap_or("-");
    let block = t.panel_block(
        format!(
            " {} · {} ",
            tr(l, "服务端实例", "Server Instance"),
            truncate_display(name, 24)
        ),
        app.control.focused_pane != FocusPane::Instances,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width < 4 || inner.height < 2 {
        return;
    }

    let pad = Rect::new(
        inner.x.saturating_add(1),
        inner.y,
        inner.width.saturating_sub(2),
        inner.height,
    );
    let row = app.active_instance_ref();
    let details = app.active_details();
    let running = app.is_running();
    let pid_str = row
        .and_then(|r| r.pid)
        .map_or_else(|| "-".into(), |p| p.to_string());
    let uptime_str = row.map_or_else(|| "0s".into(), |r| format_duration(r.uptime));
    let config_str = row.map_or_else(
        || "-".into(),
        |r| r.instance.config.display().to_string(),
    );

    let mut lines = vec![
        Line::from(vec![
            Span::styled(
                if running {
                    tr(l, " ● 运行中 ", " ● Running ")
                } else {
                    tr(l, " ○ 已停止 ", " ○ Stopped ")
                },
                if running {
                    t.badge_running()
                } else {
                    t.badge_stopped()
                },
            ),
            Span::raw("  "),
            Span::styled("CoreKind::Server", t.info_style()),
            Span::raw("  "),
            Span::styled(format!("PID {pid_str}"), t.text_style()),
            Span::raw("  "),
            Span::styled(
                format!("{}: {uptime_str}", tr(l, "运行时间", "Uptime")),
                t.muted_style(),
            ),
        ]),
        Line::from(vec![
            Span::styled(tr(l, "配置文件: ", "Config:   "), t.muted_style()),
            Span::styled(
                truncate_display(&config_str, pad.width.saturating_sub(11) as usize),
                t.text_style(),
            ),
        ]),
    ];

    let listeners = details
        .and_then(|d| d.server_status.as_ref().map(|s| &s.listeners))
        .or_else(|| details.map(|d| &d.listeners));
    if let Some(ls) = listeners {
        if !ls.is_empty() {
            lines.push(Line::from(vec![
                Span::styled(tr(l, "监听端口: ", "Listeners:"), t.muted_style()),
                Span::styled(
                    truncate_display(&ls.join(", "), pad.width.saturating_sub(11) as usize),
                    t.text_style(),
                ),
            ]));
        }
    }

    if running {
        if let Some(ss) = details.and_then(|d| d.server_status.as_ref()) {
            let stats = format!(
                "{} {} · {} {} · {} {} · ↑{} ↓{}",
                tr(l, "活跃", "Active"),
                ss.active,
                tr(l, "已接收", "Accepted"),
                ss.accepted,
                tr(l, "拒绝", "Rejected"),
                ss.rejected,
                ss.upload,
                ss.download
            );
            lines.push(Line::styled(
                truncate_display(&stats, pad.width as usize),
                t.text_style(),
            ));
        }
        if let Some(mon) = &app.monitor_snapshot {
            let cpu = mon
                .cpu_percent
                .map_or_else(|| "-".into(), |c| format!("{c:.1}%"));
            let mem = mon
                .memory_bytes
                .as_deref()
                .and_then(|s| s.parse::<u64>().ok())
                .map_or_else(|| "-".into(), format_bytes);
            let mon_line = format!("CPU: {cpu}  ·  RAM: {mem}");
            lines.push(Line::styled(
                truncate_display(&mon_line, pad.width as usize),
                t.muted_style(),
            ));
        }
    } else {
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            truncate_display(
                tr(
                    l,
                    "服务端当前处于待机状态。按 x 或 Enter 启动，或按 5 查看历史日志。",
                    "Server is stopped. Press x or Enter to start, or 5 to view logs.",
                ),
                pad.width as usize,
            ),
            t.muted_style(),
        ));
    }

    render_status_body_with_actions(app, frame, pad, lines, true);
}

fn render_stopped_core_state(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    let t = &app.theme;
    let l = app.lang;
    let name = app.active_instance_name().unwrap_or("-");
    let block = t.panel_block(
        format!(
            " {} · {} ",
            tr(l, "代理核心待机", "Core Standby"),
            truncate_display(name, 24)
        ),
        app.control.focused_pane != FocusPane::Instances,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width < 4 || inner.height < 2 {
        return;
    }

    let pad = Rect::new(
        inner.x.saturating_add(1),
        inner.y,
        inner.width.saturating_sub(2),
        inner.height,
    );
    let row = app.active_instance_ref();
    let details = app.active_details();
    let config_str = row.map_or_else(
        || "-".into(),
        |r| r.instance.config.display().to_string(),
    );

    let mut lines = vec![
        Line::from(vec![
            Span::styled(tr(l, " ○ 已停止 ", " ○ Stopped "), t.badge_stopped()),
            Span::raw("  "),
            Span::styled("CoreKind::Core", t.info_style()),
        ]),
        Line::from(vec![
            Span::styled(tr(l, "配置文件: ", "Config:   "), t.muted_style()),
            Span::styled(
                truncate_display(&config_str, pad.width.saturating_sub(11) as usize),
                t.text_style(),
            ),
        ]),
    ];

    if let Some(d) = details {
        if d.config_unavailable {
            lines.push(Line::styled(
                truncate_display(
                    tr(
                        l,
                        "配置文件暂不可用，请按 4 前往「配置」检查路径或修复内容。",
                        "Config file unavailable; press 4 to check path in Profiles.",
                    ),
                    pad.width as usize,
                ),
                t.warning_style(),
            ));
        } else {
            let summary = format!(
                "{}: {} · {}: {} · {}: {}",
                tr(l, "出站", "Outbounds"),
                d.outbound_count,
                tr(l, "规则", "Rules"),
                d.rules,
                tr(l, "自动启动", "AutoStart"),
                if d.auto_start {
                    tr(l, "是", "Yes")
                } else {
                    tr(l, "否", "No")
                }
            );
            lines.push(Line::styled(
                truncate_display(&summary, pad.width as usize),
                t.text_style(),
            ));
        }
        if let Some(rec) = &d.network_recovery {
            lines.push(Line::styled(
                truncate_display(&format!("{}: {}", tr(l, "网络恢复", "Recovery"), rec.message), pad.width as usize),
                t.info_style(),
            ));
        }
    }

    lines.push(Line::raw(""));
    lines.push(Line::styled(
        truncate_display(
            tr(
                l,
                "核心尚未运行，启动后即可在此管理策略组、切换节点与查看实时测速。",
                "Core is stopped. Press x or Enter to start, or 4 to edit Profiles.",
            ),
            pad.width as usize,
        ),
        t.muted_style(),
    ));

    render_status_body_with_actions(app, frame, pad, lines, false);
}

fn render_syncing_core_state(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    let t = &app.theme;
    let l = app.lang;
    let name = app.active_instance_name().unwrap_or("-");
    let block = t.panel_block(
        format!(
            " {} · {} ",
            tr(l, "正在连接核心", "Syncing Core"),
            truncate_display(name, 24)
        ),
        true,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width < 4 || inner.height < 2 {
        return;
    }
    let pad = Rect::new(
        inner.x.saturating_add(1),
        inner.y,
        inner.width.saturating_sub(2),
        inner.height,
    );
    let lines = vec![
        Line::raw(""),
        Line::styled(
            truncate_display(
                &format!(
                    "{} {}",
                    app.spinner_char(),
                    tr(
                        l,
                        "代理核心已启动，正在同步运行时策略组与节点状态…",
                        "Core is running; syncing runtime proxy groups and nodes…",
                    )
                ),
                pad.width as usize,
            ),
            t.accent_style(),
        ),
    ];
    render_status_body_with_actions(app, frame, pad, lines, false);
}

fn render_status_body_with_actions(
    app: &AppState,
    frame: &mut Frame<'_>,
    pad: Rect,
    lines: Vec<Line<'static>>,
    is_server: bool,
) {
    let t = &app.theme;
    let l = app.lang;
    if pad.height < 2 {
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), pad);
        return;
    }

    let body_h = pad.height.saturating_sub(1);
    frame.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: true }),
        Rect::new(pad.x, pad.y, pad.width, body_h),
    );

    let action_y = pad.y.saturating_add(pad.height.saturating_sub(1));
    let start_pill = if app.is_running() {
        (tr(l, " [x] 停止实例 ", " [x] Stop "), t.warning_style())
    } else {
        (tr(l, " [x / Enter] 启动实例 ", " [x / Enter] Start "), t.pill_style(true))
    };
    let mut btns = vec![start_pill];
    if app.is_running() {
        btns.push((tr(l, " [r] 重载 ", " [r] Reload "), t.surface_alt_style()));
        btns.push((tr(l, " [R] 重启 ", " [R] Restart "), t.surface_alt_style()));
    }
    if is_server {
        btns.push((tr(l, " [5] 日志 ", " [5] Logs "), t.surface_alt_style()));
        btns.push((tr(l, " [4] 配置 ", " [4] Profiles "), t.surface_alt_style()));
    } else {
        btns.push((tr(l, " [4] 配置 ", " [4] Profiles "), t.surface_alt_style()));
        btns.push((tr(l, " [5] 日志 ", " [5] Logs "), t.surface_alt_style()));
    }

    let mut spans = Vec::new();
    let mut used = 0usize;
    for (label, style) in btns {
        let w = display_width(label);
        if used + w > pad.width as usize {
            break;
        }
        spans.push(Span::styled(label, style));
        used += w;
        if used + 2 <= pad.width as usize {
            spans.push(Span::raw("  "));
            used += 2;
        }
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)),
        Rect::new(pad.x, action_y, pad.width, 1),
    );
}

fn mode_short_label(mode: &str, lang: Lang) -> String {
    match mode.to_ascii_lowercase().as_str() {
        "select" => tr(lang, "手选", "SEL ").to_owned(),
        "auto" | "url_test" | "url-test" => tr(lang, "自动", "AUTO").to_owned(),
        "fallback" => tr(lang, "备援", "FALL").to_owned(),
        "load_balance" | "load-balance" => tr(lang, "均衡", "LB  ").to_owned(),
        "relay" => tr(lang, "中继", "RLY ").to_owned(),
        _ => pad_display(&mode.to_ascii_uppercase(), 4),
    }
}

fn render_groups_pane(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    let t = &app.theme;
    let l = app.lang;
    let focused = app.control.focused_pane == FocusPane::Groups;
    let snap = app.snapshot();
    let count = snap.map_or(0, |s| s.groups.len());
    let title = format!(" {} ({count}) ", tr(l, "策略组", "Proxy Groups"));
    let block = t.panel_block(title, focused);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let Some(snap) = snap else {
        return;
    };
    if snap.groups.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::styled(
                truncate_display(tr(l, "暂无策略组", "No proxy groups"), inner.width as usize),
                t.muted_style(),
            )),
            inner,
        );
        return;
    }

    let view_rows = inner.height as usize;
    let sel = app
        .control
        .selected_group
        .min(snap.groups.len().saturating_sub(1));
    let scroll = effective_scroll(sel, app.control.group_scroll, view_rows, snap.groups.len());

    let w = inner.width as usize;
    let mode_w = 4usize;
    let prefix_w = 3usize; // "▸● "
    let rem = w.saturating_sub(prefix_w + mode_w + 2);
    let name_w = (rem * 55 / 100).max(4).min(rem);
    let cur_w = rem.saturating_sub(name_w);

    for (row_idx, (g_idx, group)) in snap
        .groups
        .iter()
        .enumerate()
        .skip(scroll)
        .take(view_rows)
        .enumerate()
    {
        let row_rect = Rect::new(inner.x, inner.y.saturating_add(row_idx as u16), inner.width, 1);
        let is_sel = g_idx == sel;
        let cursor = if is_sel { "▸" } else { " " };
        let (dot, dot_style) = if group.testing {
            (app.spinner_char(), t.accent_style())
        } else if group.selected.is_some() {
            ("●", t.success_style())
        } else {
            ("○", t.muted_style())
        };
        let mode_lbl = mode_short_label(&group.mode, l);
        let gname = pad_display(&group.name, name_w);
        let current = group.selected.as_deref().unwrap_or("-");
        let cur_disp = pad_display(current, cur_w);

        let line = if is_sel {
            if t.is_mono() {
                Line::styled(
                    truncate_display(&format!("{cursor}{dot} {gname} {mode_lbl} {cur_disp}"), w),
                    t.selection_style(),
                )
            } else {
                let row_bg = if focused { t.selection } else { t.surface_alt };
                let base = Style::default().bg(row_bg);
                Line::from(vec![
                    Span::styled(cursor, t.accent_style().bg(row_bg)),
                    Span::styled(dot, dot_style.bg(row_bg)),
                    Span::styled(" ", base),
                    Span::styled(
                        gname,
                        t.text_style().bg(row_bg).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(" ", base),
                    Span::styled(mode_lbl, t.info_style().bg(row_bg)),
                    Span::styled(" ", base),
                    Span::styled(cur_disp, t.accent_style().bg(row_bg)),
                ])
            }
        } else {
            Line::from(vec![
                Span::styled(cursor, t.muted_style()),
                Span::styled(dot, dot_style),
                Span::raw(" "),
                Span::styled(gname, t.text_style()),
                Span::raw(" "),
                Span::styled(mode_lbl, t.info_style()),
                Span::raw(" "),
                Span::styled(cur_disp, t.muted_style()),
            ])
        };
        frame.render_widget(Paragraph::new(line), row_rect);
    }
}

fn render_nodes_pane(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    let t = &app.theme;
    let l = app.lang;
    let focused = app.control.focused_pane == FocusPane::Nodes;

    let Some(group) = current_group(app) else {
        let block = t.panel_block(format!(" {} ", tr(l, "节点列表", "Nodes")), focused);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width > 0 && inner.height > 0 {
            frame.render_widget(
                Paragraph::new(Line::styled(
                    truncate_display(tr(l, "未选择策略组", "No group selected"), inner.width as usize),
                    t.muted_style(),
                )),
                inner,
            );
        }
        return;
    };

    let visible = filtered_members(group, &app.control.filter.text);
    let title = if app.control.filter.text.trim().is_empty() {
        format!(
            " {} · {} ({}) ",
            tr(l, "节点", "Nodes"),
            truncate_display(&group.name, 18),
            group.members.len()
        )
    } else {
        format!(
            " {} · {} ({}/{}) ",
            tr(l, "节点", "Nodes"),
            truncate_display(&group.name, 14),
            visible.len(),
            group.members.len()
        )
    };
    let block = t.panel_block(title, focused);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let has_chain = show_chain_banner(app, group);
    let toolbar_h: u16 = if inner.height >= 3 { 1 } else { 0 };
    let chain_h: u16 = if has_chain && inner.height >= 5 { 1 } else { 0 };
    let header_h: u16 = if inner.height >= 2 + toolbar_h + chain_h {
        1
    } else {
        0
    };

    let mut cur_y = inner.y;
    if toolbar_h == 1 {
        let bar_rect = Rect::new(inner.x, cur_y, inner.width, 1);
        render_nodes_toolbar(app, group, visible.len(), bar_rect, frame);
        cur_y = cur_y.saturating_add(1);
    }

    if chain_h == 1 {
        let chain_rect = Rect::new(inner.x, cur_y, inner.width, 1);
        render_chain_banner(app, group, chain_rect, frame);
        cur_y = cur_y.saturating_add(1);
    }

    let list_h = inner.height.saturating_sub(cur_y.saturating_sub(inner.y));
    let cols = compute_node_columns(inner.width as usize);

    if header_h == 1 && list_h >= 2 {
        let hdr_rect = Rect::new(inner.x, cur_y, inner.width, 1);
        let hdr_text = if cols.delay_w > 0 {
            format!(
                "  {} {} {}",
                pad_display(tr(l, "节点名称", "Member"), cols.name_w),
                pad_display(tr(l, "延迟", "Delay"), cols.delay_w),
                pad_display(tr(l, "状态", "Status"), cols.status_w),
            )
        } else {
            format!("  {}", pad_display(tr(l, "节点名称", "Member"), cols.name_w))
        };
        let hdr_line = Line::styled(hdr_text, t.muted_style());
        frame.render_widget(Paragraph::new(hdr_line), hdr_rect);
        cur_y = cur_y.saturating_add(1);
    }

    let rows_h = inner.height.saturating_sub(cur_y.saturating_sub(inner.y)) as usize;
    if rows_h == 0 {
        return;
    }

    if visible.is_empty() {
        let msg = if group.members.is_empty() {
            tr(l, "该策略组暂无节点", "No members in this group")
        } else {
            tr(
                l,
                "没有匹配筛选条件的节点 (按 Esc 清除)",
                "No matching nodes (press Esc to clear filter)",
            )
        };
        frame.render_widget(
            Paragraph::new(Line::styled(
                truncate_display(msg, inner.width as usize),
                t.muted_style(),
            )),
            Rect::new(inner.x, cur_y, inner.width, 1),
        );
        return;
    }

    let sel = app
        .control
        .selected_member
        .min(visible.len().saturating_sub(1));
    let scroll = effective_scroll(sel, app.control.member_scroll, rows_h, visible.len());

    for (row_offset, (v_idx, (_, member))) in visible
        .iter()
        .enumerate()
        .skip(scroll)
        .take(rows_h)
        .enumerate()
    {
        let r_rect = Rect::new(inner.x, cur_y.saturating_add(row_offset as u16), inner.width, 1);
        let is_cursor = v_idx == sel;
        let is_active = group.selected.as_deref() == Some(member.name.as_str());

        let (marker, marker_style) = if is_active {
            ("●", t.success_style())
        } else if is_cursor && focused {
            ("▸", t.accent_style())
        } else {
            (" ", t.muted_style())
        };

        let delay_raw = if member.alive == Some(false) {
            "--".to_owned()
        } else {
            member
                .delay_ms
                .map_or_else(|| "--".to_owned(), |ms| format!("{ms} ms"))
        };
        let delay_style = t.latency_style(member.delay_ms, member.alive);

        let (status_raw, status_style) = member_status_badge(member, is_active, group.testing, l, t);

        let name_str = pad_display(&member.name, cols.name_w);
        let delay_str = pad_display(&delay_raw, cols.delay_w);
        let status_str = pad_display(status_raw, cols.status_w);

        let line = if is_cursor {
            if t.is_mono() {
                let text = if cols.delay_w > 0 {
                    format!("{marker} {name_str} {delay_str} {status_str}")
                } else {
                    format!("{marker} {name_str}")
                };
                Line::styled(
                    truncate_display(&text, inner.width as usize),
                    t.selection_style(),
                )
            } else {
                let row_bg = if focused { t.selection } else { t.surface_alt };
                let base = Style::default().bg(row_bg);
                let mut spans = vec![
                    Span::styled(marker, marker_style.bg(row_bg)),
                    Span::styled(" ", base),
                    Span::styled(
                        name_str,
                        t.text_style().bg(row_bg).add_modifier(Modifier::BOLD),
                    ),
                ];
                if cols.delay_w > 0 {
                    spans.push(Span::styled(" ", base));
                    spans.push(Span::styled(delay_str, delay_style.bg(row_bg)));
                    spans.push(Span::styled(" ", base));
                    spans.push(Span::styled(status_str, status_style.bg(row_bg)));
                }
                Line::from(spans)
            }
        } else {
            let mut spans = vec![
                Span::styled(marker, marker_style),
                Span::raw(" "),
                Span::styled(
                    name_str,
                    if is_active {
                        t.text_style().add_modifier(Modifier::BOLD)
                    } else {
                        t.text_style()
                    },
                ),
            ];
            if cols.delay_w > 0 {
                spans.push(Span::raw(" "));
                spans.push(Span::styled(delay_str, delay_style));
                spans.push(Span::raw(" "));
                spans.push(Span::styled(status_str, status_style));
            }
            Line::from(spans)
        };
        frame.render_widget(Paragraph::new(line), r_rect);
    }
}

struct NodeCols {
    name_w: usize,
    delay_w: usize,
    status_w: usize,
}

fn compute_node_columns(width: usize) -> NodeCols {
    // Format: "<m> <name> <delay> <status>" => 2 + name + 1 + delay + 1 + status
    if width < 22 {
        let name_w = width.saturating_sub(2);
        return NodeCols {
            name_w,
            delay_w: 0,
            status_w: 0,
        };
    }
    let delay_w = if width >= 36 { 8 } else { 6 };
    let status_w = if width >= 44 { 9 } else { 6 };
    let fixed = 4 + delay_w + status_w;
    let name_w = width.saturating_sub(fixed).max(6);
    NodeCols {
        name_w,
        delay_w,
        status_w,
    }
}

fn member_status_badge<'a>(
    member: &Member,
    is_active: bool,
    group_testing: bool,
    lang: Lang,
    t: &Theme,
) -> (&'a str, Style) {
    if member.alive == Some(false) {
        return (tr(lang, "超时/失败", "timeout"), t.danger_style());
    }
    if is_active {
        return (tr(lang, "当前已选", "active"), t.success_style());
    }
    if member.delay_ms.is_some() || member.alive == Some(true) {
        return (tr(lang, "可用", "ok"), t.success_style());
    }
    if group_testing {
        return (tr(lang, "测速中", "probing"), t.accent_style());
    }
    (tr(lang, "未测", "untested"), t.muted_style())
}

fn render_nodes_toolbar(
    app: &AppState,
    group: &Group,
    matched: usize,
    area: Rect,
    frame: &mut Frame<'_>,
) {
    let t = &app.theme;
    let l = app.lang;

    if app.control.filter_active {
        let suffix = format!(
            " ({matched}/{})  Enter {} · Esc {}",
            group.members.len(),
            tr(l, "应用", "apply"),
            tr(l, "清除", "clear")
        );
        let budget = (area.width as usize).saturating_sub(4 + display_width(&suffix));
        let query_disp = truncate_display(&app.control.filter.text, budget);
        let line = Line::from(vec![
            Span::styled(" / ", t.accent_style()),
            Span::styled(query_disp, t.text_style()),
            Span::styled("█", t.accent_style()),
            Span::styled(suffix, t.muted_style()),
        ]);
        frame.render_widget(Paragraph::new(line).style(t.surface_alt_style()), area);
        return;
    }

    let filter_btn = if app.control.filter.text.is_empty() {
        tr(l, " [/] 筛选 ", " [/] Filter ")
    } else {
        tr(l, " [/] 改筛选 ", " [/] Edit Filter ")
    };
    let mut items: Vec<(&str, Style)> = vec![
        (filter_btn, t.surface_alt_style()),
        (tr(l, " [u/p] 测速 ", " [u/p] Probe "), t.surface_alt_style()),
        (tr(l, " [i] 出口IP ", " [i] ExitIP "), t.surface_alt_style()),
    ];
    if group_has_custom_chain(app, group) {
        items.push((tr(l, " [c] 重置链 ", " [c] ResetChain "), t.warning_style()));
    }

    let mut spans = Vec::new();
    let mut used = 0usize;
    for (label, style) in items {
        let w = display_width(label);
        if used + w > area.width as usize {
            break;
        }
        spans.push(Span::styled(label, style));
        used += w;
        if used + 1 <= area.width as usize {
            spans.push(Span::raw(" "));
            used += 1;
        }
    }

    if !app.control.filter.text.is_empty() && used + 6 <= area.width as usize {
        let chip = format!(
            "\"{}\" ({matched}/{})",
            app.control.filter.text.trim(),
            group.members.len()
        );
        spans.push(Span::styled(
            truncate_display(&chip, (area.width as usize).saturating_sub(used)),
            t.info_style(),
        ));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_chain_banner(app: &AppState, group: &Group, area: Rect, frame: &mut Frame<'_>) {
    let t = &app.theme;
    let l = app.lang;
    let preview = chain_preview_for(app, &group.name);
    let text = if let Some(p) = preview {
        let hops = if p.hops.is_empty() {
            "-".to_owned()
        } else {
            p.hops
                .iter()
                .map(|h| {
                    if h.protocol.is_empty() {
                        h.name.clone()
                    } else {
                        format!("{}({})", h.name, h.protocol)
                    }
                })
                .collect::<Vec<_>>()
                .join(" → ")
        };
        if let Some(issue) = &p.issue {
            format!("{} {hops} · ! {issue}", tr(l, "链路:", "Chain:"))
        } else if group_has_custom_chain(app, group) {
            format!(
                "{} {hops}  [c] {}",
                tr(l, "中继链:", "Chain:"),
                tr(l, "重置", "Reset")
            )
        } else {
            format!("{} {hops} ({})", tr(l, "链路:", "Chain:"), p.status)
        }
    } else {
        format!(
            "{} {}",
            tr(l, "链路:", "Chain:"),
            tr(
                l,
                "未覆盖运行时中继链（配置 relay 后可按 c 重置）",
                "No custom runtime relay chain on this group",
            )
        )
    };
    let style = if preview.is_some_and(|p| p.issue.is_some()) {
        t.warning_style()
    } else {
        t.info_style()
    };
    frame.render_widget(
        Paragraph::new(Line::styled(
            truncate_display(&text, area.width as usize),
            style,
        )),
        area,
    );
}

pub fn handle_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    if app.control.filter_active {
        return handle_filter_key(app, key);
    }

    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('r') {
        app.send(UiCommand::Refresh);
        return KeyOutcome::Handled;
    }
    if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
        return KeyOutcome::Ignored;
    }

    match key.code {
        KeyCode::F(5) => {
            app.send(UiCommand::Refresh);
            return KeyOutcome::Handled;
        }
        KeyCode::Char('x') => {
            toggle_start_stop(app);
            return KeyOutcome::Handled;
        }
        KeyCode::Char('r') => {
            reload_active(app);
            return KeyOutcome::Handled;
        }
        KeyCode::Char('R') => {
            restart_active(app);
            return KeyOutcome::Handled;
        }
        KeyCode::Char('S') => {
            update_subscriptions(app);
            return KeyOutcome::Handled;
        }
        KeyCode::Char('[') => {
            cycle_instance(app, false);
            return KeyOutcome::Handled;
        }
        KeyCode::Char(']') => {
            cycle_instance(app, true);
            return KeyOutcome::Handled;
        }
        _ => {}
    }

    if app.instances.is_empty() && !(app.core_online && app.snapshot().is_some()) {
        if matches!(key.code, KeyCode::Enter | KeyCode::Char(' ')) {
            app.switch_tab(WorkspaceTab::Profiles);
            return KeyOutcome::Handled;
        }
        return KeyOutcome::Ignored;
    }

    if is_core_runtime_online(app) {
        return handle_core_online_key(app, key);
    }

    // Stopped Core / Syncing Core / Server instance navigation
    handle_non_core_key(app, key)
}

fn handle_filter_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    match key.code {
        KeyCode::Enter => {
            app.control.filter_active = false;
            app.control.focused_pane = FocusPane::Nodes;
            app.control.selected_member = 0;
            app.control.member_scroll = 0;
            KeyOutcome::Handled
        }
        KeyCode::Esc => {
            app.control.filter = TextInput::default();
            app.control.filter_active = false;
            app.control.selected_member = 0;
            app.control.member_scroll = 0;
            KeyOutcome::Handled
        }
        KeyCode::Up => {
            move_member_selection(app, -1);
            KeyOutcome::Handled
        }
        KeyCode::Down => {
            move_member_selection(app, 1);
            KeyOutcome::Handled
        }
        _ => {
            app.control.filter.key(key);
            app.control.selected_member = 0;
            app.control.member_scroll = 0;
            KeyOutcome::Handled
        }
    }
}

fn handle_non_core_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    match key.code {
        KeyCode::Tab | KeyCode::BackTab => {
            if !app.instances.is_empty() {
                app.control.focused_pane = if app.control.focused_pane == FocusPane::Instances {
                    FocusPane::Groups
                } else {
                    FocusPane::Instances
                };
            }
            KeyOutcome::Handled
        }
        KeyCode::Left | KeyCode::Char('h') | KeyCode::Up | KeyCode::Char('k')
            if app.control.focused_pane == FocusPane::Instances =>
        {
            move_instance_selection(app, -1);
            KeyOutcome::Handled
        }
        KeyCode::Right | KeyCode::Down | KeyCode::Char('j')
            if app.control.focused_pane == FocusPane::Instances =>
        {
            move_instance_selection(app, 1);
            KeyOutcome::Handled
        }
        KeyCode::Home | KeyCode::Char('g')
            if app.control.focused_pane == FocusPane::Instances =>
        {
            app.control.selected_instance = 0;
            KeyOutcome::Handled
        }
        KeyCode::End | KeyCode::Char('G')
            if app.control.focused_pane == FocusPane::Instances =>
        {
            app.control.selected_instance = app.instances.len().saturating_sub(1);
            KeyOutcome::Handled
        }
        KeyCode::Enter | KeyCode::Char(' ') => {
            if app.control.focused_pane == FocusPane::Instances && !app.instances.is_empty() {
                let idx = app
                    .control
                    .selected_instance
                    .min(app.instances.len().saturating_sub(1));
                let switching = app
                    .instances
                    .get(idx)
                    .is_some_and(|r| app.active_instance.as_deref() != Some(r.instance.name.as_str()));
                if switching {
                    activate_instance(app, idx);
                    return KeyOutcome::Handled;
                }
            }
            if !app.is_running() {
                if let Some(inst) = app.active_instance_name().map(str::to_owned) {
                    app.send(UiCommand::StartInstance { instance: inst });
                    return KeyOutcome::Handled;
                }
            }
            KeyOutcome::Handled
        }
        _ => KeyOutcome::Ignored,
    }
}

fn handle_core_online_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    match key.code {
        KeyCode::Char('/') => {
            app.control.filter_active = true;
            app.control.focused_pane = FocusPane::Nodes;
            return KeyOutcome::Handled;
        }
        KeyCode::Char('u') | KeyCode::Char('p') => {
            trigger_test_group(app);
            return KeyOutcome::Handled;
        }
        KeyCode::Char('i') => {
            trigger_exit_probe(app);
            return KeyOutcome::Handled;
        }
        KeyCode::Char('c') => {
            trigger_reset_or_note_chain(app);
            return KeyOutcome::Handled;
        }
        KeyCode::Esc => {
            if !app.control.filter.text.is_empty() {
                app.control.filter = TextInput::default();
                app.control.selected_member = 0;
                app.control.member_scroll = 0;
                return KeyOutcome::Handled;
            }
            if app.control.chain_note_group.is_some() {
                app.control.chain_note_group = None;
                return KeyOutcome::Handled;
            }
            return KeyOutcome::Ignored;
        }
        KeyCode::Tab => {
            app.control.focused_pane = match app.control.focused_pane {
                FocusPane::Instances => FocusPane::Groups,
                FocusPane::Groups => FocusPane::Nodes,
                FocusPane::Nodes => FocusPane::Instances,
            };
            return KeyOutcome::Handled;
        }
        KeyCode::BackTab => {
            app.control.focused_pane = match app.control.focused_pane {
                FocusPane::Instances => FocusPane::Nodes,
                FocusPane::Groups => FocusPane::Instances,
                FocusPane::Nodes => FocusPane::Groups,
            };
            return KeyOutcome::Handled;
        }
        _ => {}
    }

    match app.control.focused_pane {
        FocusPane::Instances => match key.code {
            KeyCode::Left | KeyCode::Char('h') | KeyCode::Up | KeyCode::Char('k') => {
                move_instance_selection(app, -1);
                KeyOutcome::Handled
            }
            KeyCode::Right => {
                if app.instances.len() > 1 {
                    move_instance_selection(app, 1);
                } else {
                    app.control.focused_pane = FocusPane::Groups;
                }
                KeyOutcome::Handled
            }
            KeyCode::Down | KeyCode::Char('j') => {
                move_instance_selection(app, 1);
                KeyOutcome::Handled
            }
            KeyCode::Home | KeyCode::Char('g') => {
                app.control.selected_instance = 0;
                KeyOutcome::Handled
            }
            KeyCode::End | KeyCode::Char('G') => {
                app.control.selected_instance = app.instances.len().saturating_sub(1);
                KeyOutcome::Handled
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                let idx = app
                    .control
                    .selected_instance
                    .min(app.instances.len().saturating_sub(1));
                activate_instance(app, idx);
                KeyOutcome::Handled
            }
            _ => KeyOutcome::Ignored,
        },
        FocusPane::Groups => match key.code {
            KeyCode::Right | KeyCode::Enter | KeyCode::Char(' ') => {
                app.control.focused_pane = FocusPane::Nodes;
                KeyOutcome::Handled
            }
            KeyCode::Left | KeyCode::Char('h') => {
                if !app.instances.is_empty() {
                    app.control.focused_pane = FocusPane::Instances;
                }
                KeyOutcome::Handled
            }
            KeyCode::Up | KeyCode::Char('k') => {
                move_group_selection(app, -1);
                KeyOutcome::Handled
            }
            KeyCode::Down | KeyCode::Char('j') => {
                move_group_selection(app, 1);
                KeyOutcome::Handled
            }
            KeyCode::PageUp => {
                move_group_selection(app, -8);
                KeyOutcome::Handled
            }
            KeyCode::PageDown => {
                move_group_selection(app, 8);
                KeyOutcome::Handled
            }
            KeyCode::Home | KeyCode::Char('g') => {
                set_group_selection(app, 0);
                KeyOutcome::Handled
            }
            KeyCode::End | KeyCode::Char('G') => {
                let last = app.snapshot().map_or(0, |s| s.groups.len().saturating_sub(1));
                set_group_selection(app, last);
                KeyOutcome::Handled
            }
            _ => KeyOutcome::Ignored,
        },
        FocusPane::Nodes => match key.code {
            KeyCode::Left | KeyCode::Char('h') => {
                app.control.focused_pane = FocusPane::Groups;
                KeyOutcome::Handled
            }
            KeyCode::Up | KeyCode::Char('k') => {
                move_member_selection(app, -1);
                KeyOutcome::Handled
            }
            KeyCode::Down | KeyCode::Char('j') => {
                move_member_selection(app, 1);
                KeyOutcome::Handled
            }
            KeyCode::PageUp => {
                move_member_selection(app, -10);
                KeyOutcome::Handled
            }
            KeyCode::PageDown => {
                move_member_selection(app, 10);
                KeyOutcome::Handled
            }
            KeyCode::Home | KeyCode::Char('g') => {
                app.control.selected_member = 0;
                app.control.member_scroll = 0;
                KeyOutcome::Handled
            }
            KeyCode::End | KeyCode::Char('G') => {
                if let Some(group) = current_group(app) {
                    let count = filtered_members(group, &app.control.filter.text).len();
                    app.control.selected_member = count.saturating_sub(1);
                }
                KeyOutcome::Handled
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                select_highlighted_member(app);
                KeyOutcome::Handled
            }
            _ => KeyOutcome::Ignored,
        },
    }
}

fn move_instance_selection(app: &mut AppState, delta: isize) {
    let len = app.instances.len();
    if len == 0 {
        app.control.selected_instance = 0;
        return;
    }
    let cur = app.control.selected_instance.min(len - 1) as isize;
    app.control.selected_instance = (cur + delta).clamp(0, (len - 1) as isize) as usize;
}

fn set_group_selection(app: &mut AppState, idx: usize) {
    let len = app.snapshot().map_or(0, |s| s.groups.len());
    let clamped = idx.min(len.saturating_sub(1));
    if app.control.selected_group != clamped {
        app.control.selected_group = clamped;
        app.control.selected_member = 0;
        app.control.member_scroll = 0;
    }
}

fn move_group_selection(app: &mut AppState, delta: isize) {
    let len = app.snapshot().map_or(0, |s| s.groups.len());
    if len == 0 {
        app.control.selected_group = 0;
        return;
    }
    let cur = app.control.selected_group.min(len - 1) as isize;
    let next = (cur + delta).clamp(0, (len - 1) as isize) as usize;
    set_group_selection(app, next);
}

fn move_member_selection(app: &mut AppState, delta: isize) {
    let len = current_group(app)
        .map(|g| filtered_members(g, &app.control.filter.text).len())
        .unwrap_or(0);
    if len == 0 {
        app.control.selected_member = 0;
        app.control.member_scroll = 0;
        return;
    }
    let cur = app.control.selected_member.min(len - 1) as isize;
    app.control.selected_member = (cur + delta).clamp(0, (len - 1) as isize) as usize;
}

fn toggle_start_stop(app: &mut AppState) {
    let Some(inst) = app.active_instance_name().map(str::to_owned) else {
        app.set_toast(
            false,
            tr(
                app.lang,
                "请先在「配置」中创建实例",
                "Create an instance in Profiles first",
            ),
        );
        return;
    };
    if app.is_running() {
        app.send(UiCommand::StopInstance { instance: inst });
    } else {
        app.send(UiCommand::StartInstance { instance: inst });
    }
}

fn reload_active(app: &mut AppState) {
    let Some(inst) = app.active_instance_name().map(str::to_owned) else {
        return;
    };
    if !app.is_running() {
        app.set_toast(
            false,
            tr(app.lang, "实例未运行，无法重载", "Instance is not running"),
        );
        return;
    }
    app.send(UiCommand::ReloadInstance { instance: inst });
}

fn restart_active(app: &mut AppState) {
    let Some(inst) = app.active_instance_name().map(str::to_owned) else {
        return;
    };
    app.send(UiCommand::RestartInstance { instance: inst });
}

fn update_subscriptions(app: &mut AppState) {
    let Some(inst) = app.active_instance_name().map(str::to_owned) else {
        return;
    };
    if app.active_kind() == Some(CoreKind::Server) {
        app.set_toast(
            false,
            tr(
                app.lang,
                "服务端实例不支持订阅更新",
                "Server instances do not support subscriptions",
            ),
        );
        return;
    }
    app.send(UiCommand::UpdateSubscriptions { instance: inst });
}

fn select_highlighted_member(app: &mut AppState) {
    let Some(inst) = app.active_instance_name().map(str::to_owned) else {
        return;
    };
    let Some(group) = current_group(app) else {
        return;
    };
    let visible = filtered_members(group, &app.control.filter.text);
    if visible.is_empty() {
        return;
    }
    let idx = app.control.selected_member.min(visible.len() - 1);
    let member = visible[idx].1.name.clone();
    let group_name = group.name.clone();
    app.send(UiCommand::SelectMember {
        instance: inst,
        group: group_name,
        member,
    });
}

fn trigger_test_group(app: &mut AppState) {
    let Some(inst) = app.active_instance_name().map(str::to_owned) else {
        return;
    };
    let Some(group_name) = current_group(app).map(|g| g.name.clone()) else {
        return;
    };
    app.send(UiCommand::TestGroup {
        instance: inst,
        group: group_name,
    });
}

fn trigger_exit_probe(app: &mut AppState) {
    let Some(inst) = app.active_instance_name().map(str::to_owned) else {
        return;
    };
    let Some(group) = current_group(app) else {
        return;
    };
    let visible = filtered_members(group, &app.control.filter.text);
    let highlighted = if !visible.is_empty() {
        let idx = app.control.selected_member.min(visible.len() - 1);
        Some(visible[idx].1.name.clone())
    } else {
        None
    };
    let outbound = if app.control.focused_pane == FocusPane::Nodes {
        highlighted
            .or_else(|| group.selected.clone())
            .unwrap_or_else(|| group.name.clone())
    } else {
        group
            .selected
            .clone()
            .or(highlighted)
            .unwrap_or_else(|| group.name.clone())
    };
    app.send(UiCommand::ExitProbe {
        instance: inst,
        outbound,
        ip: true,
    });
}

fn trigger_reset_or_note_chain(app: &mut AppState) {
    let Some(inst) = app.active_instance_name().map(str::to_owned) else {
        return;
    };
    let Some(group) = current_group(app).cloned() else {
        return;
    };
    if group_has_custom_chain(app, &group) {
        app.control.chain_note_group = None;
        app.send(UiCommand::SetChain {
            instance: inst,
            group: group.name,
            members: None,
        });
    } else if app.control.chain_note_group.as_deref() == Some(group.name.as_str()) {
        app.control.chain_note_group = None;
    } else {
        app.control.chain_note_group = Some(group.name.clone());
        app.set_toast(
            true,
            format!(
                "{}: {}",
                group.name,
                tr(
                    app.lang,
                    "当前无自定义运行时中继链",
                    "No custom runtime relay chain",
                )
            ),
        );
    }
}

pub fn handle_mouse(app: &mut AppState, mouse: MouseEvent, area: Rect) -> bool {
    if area.width < 12 || area.height < 4 {
        return false;
    }
    let geom = compute_geometry(app, area);

    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            for hb in geom.hitboxes {
                if contains(hb.rect, mouse.column, mouse.row) {
                    apply_click_target(app, hb.target);
                    return true;
                }
            }
            false
        }
        MouseEventKind::ScrollUp => handle_scroll(app, &geom, mouse.column, mouse.row, -1),
        MouseEventKind::ScrollDown => handle_scroll(app, &geom, mouse.column, mouse.row, 1),
        _ => false,
    }
}

fn apply_click_target(app: &mut AppState, target: ClickTarget) {
    match target {
        ClickTarget::SelectInstance(idx) => {
            app.control.focused_pane = FocusPane::Instances;
            activate_instance(app, idx);
        }
        ClickTarget::ToggleStartStop => toggle_start_stop(app),
        ClickTarget::ReloadInstance => reload_active(app),
        ClickTarget::RestartInstance => restart_active(app),
        ClickTarget::UpdateSubscriptions => update_subscriptions(app),
        ClickTarget::OpenProfiles => app.switch_tab(WorkspaceTab::Profiles),
        ClickTarget::OpenLogs => app.switch_tab(WorkspaceTab::Logs),
        ClickTarget::FocusInstances => app.control.focused_pane = FocusPane::Instances,
        ClickTarget::FocusGroups => app.control.focused_pane = FocusPane::Groups,
        ClickTarget::FocusNodes => app.control.focused_pane = FocusPane::Nodes,
        ClickTarget::SelectGroup(idx) => {
            app.control.focused_pane = FocusPane::Groups;
            set_group_selection(app, idx);
        }
        ClickTarget::SelectMember(idx) => {
            app.control.focused_pane = FocusPane::Nodes;
            app.control.selected_member = idx;
            select_highlighted_member(app);
        }
        ClickTarget::TestGroup => trigger_test_group(app),
        ClickTarget::ExitProbe => trigger_exit_probe(app),
        ClickTarget::ToggleFilter => {
            app.control.focused_pane = FocusPane::Nodes;
            app.control.filter_active = !app.control.filter_active;
        }
        ClickTarget::ResetChain => trigger_reset_or_note_chain(app),
    }
}

fn handle_scroll(
    app: &mut AppState,
    geom: &LayoutGeometry,
    col: u16,
    row: u16,
    delta: isize,
) -> bool {
    if geom
        .groups_pane
        .is_some_and(|r| contains(r, col, row))
    {
        move_group_selection(app, delta);
        if let Some(list) = geom.groups_list {
            let total = app.snapshot().map_or(0, |s| s.groups.len());
            app.control.group_scroll = effective_scroll(
                app.control.selected_group,
                app.control.group_scroll,
                list.height as usize,
                total,
            );
        }
        return true;
    }
    if geom
        .nodes_pane
        .is_some_and(|r| contains(r, col, row))
    {
        move_member_selection(app, delta);
        if let Some(list) = geom.nodes_list {
            let total = current_group(app)
                .map(|g| filtered_members(g, &app.control.filter.text).len())
                .unwrap_or(0);
            app.control.member_scroll = effective_scroll(
                app.control.selected_member,
                app.control.member_scroll,
                list.height as usize,
                total,
            );
        }
        return true;
    }
    if geom
        .instances_card
        .is_some_and(|r| contains(r, col, row))
        && !app.instances.is_empty()
    {
        move_instance_selection(app, delta);
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::protocol::{Instance, InstanceDetails, Row};
    use crate::v2::action::{BackendEvent, ExitProbeResult};
    use crate::v2::shell;
    use astra_ipc::management::v2::{MonitorSnapshot, ServerSnapshot};
    use astra_model::runtime::{
        ChainHop, ChainPath, ChainTelemetry, DnsResolverStatus, DnsServer, EgressStatus, Mode,
        RuntimeTelemetry, RuntimeView,
    };
    use ratatui::{backend::TestBackend, Terminal};
    use std::{
        collections::{BTreeMap, HashMap},
        path::PathBuf,
    };
    use tokio::sync::mpsc;

    fn make_app() -> (AppState, mpsc::UnboundedReceiver<UiCommand>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let context = crate::windows::Context {
            executable: PathBuf::from("astra-tui"),
            home: PathBuf::from("state"),
            config: PathBuf::from("config"),
            bin: PathBuf::from("bin"),
            language: crate::i18n::Language::English,
        };
        let app = AppState::new(
            PathBuf::from("management.sock"),
            context,
            crate::windows::Launch::default(),
            tx,
        );
        (app, rx)
    }

    fn core_row(name: &str, pid: Option<u32>, uptime: u64) -> Row {
        Row {
            instance: Instance {
                name: name.into(),
                kind: CoreKind::Core,
                config: PathBuf::from(format!("{name}.toml")),
            },
            pid,
            state: if pid.is_some() {
                "Running".into()
            } else {
                "Stopped".into()
            },
            uptime,
            changed: false,
        }
    }

    fn server_row(name: &str, pid: Option<u32>, uptime: u64) -> Row {
        Row {
            instance: Instance {
                name: name.into(),
                kind: CoreKind::Server,
                config: PathBuf::from(format!("{name}.toml")),
            },
            pid,
            state: if pid.is_some() {
                "Running".into()
            } else {
                "Stopped".into()
            },
            uptime,
            changed: false,
        }
    }

    fn sample_runtime() -> RuntimeView {
        let mut previews = BTreeMap::new();
        previews.insert(
            "RelayGroup".into(),
            ChainPath {
                hops: vec![
                    ChainHop {
                        name: "entry".into(),
                        protocol: "vless".into(),
                    },
                    ChainHop {
                        name: "exit".into(),
                        protocol: "ss".into(),
                    },
                ],
                groups: vec!["RelayGroup".into()],
                status: "custom".into(),
                issue: None,
            },
        );
        RuntimeView {
            snapshot: Snapshot {
                pid: 4210,
                mode: Mode::Rule,
                system_proxy: true,
                tun: false,
                allow_lan: false,
                upload: 8_500_000,
                download: 44_100_000,
                proxy_upload: 6_200_000,
                proxy_download: 38_000_000,
                active: 14,
                total: 230,
                truncated: false,
                connections: vec![],
                groups: vec![
                    Group {
                        name: "Proxy".into(),
                        mode: "select".into(),
                        selected: Some("HK-01 香港".into()),
                        testing: false,
                        members: vec![
                            Member {
                                name: "HK-01 香港".into(),
                                delay_ms: Some(42),
                                alive: Some(true),
                            },
                            Member {
                                name: "SG-02 新加坡".into(),
                                delay_ms: Some(123),
                                alive: Some(true),
                            },
                            Member {
                                name: "US-03 故障节点".into(),
                                delay_ms: None,
                                alive: Some(false),
                            },
                        ],
                    },
                    Group {
                        name: "AutoFast".into(),
                        mode: "auto".into(),
                        selected: Some("JP-01".into()),
                        testing: true,
                        members: vec![
                            Member {
                                name: "JP-01".into(),
                                delay_ms: Some(88),
                                alive: Some(true),
                            },
                            Member {
                                name: "DIRECT".into(),
                                delay_ms: None,
                                alive: None,
                            },
                        ],
                    },
                    Group {
                        name: "RelayGroup".into(),
                        mode: "relay".into(),
                        selected: Some("exit".into()),
                        testing: false,
                        members: vec![Member {
                            name: "exit".into(),
                            delay_ms: Some(210),
                            alive: Some(true),
                        }],
                    },
                ],
            },
            telemetry: Some(RuntimeTelemetry {
                egress: Some(Box::new(EgressStatus {
                    mode: "auto".into(),
                    configured_interface: None,
                    interface: Some("en0".into()),
                    friendly_name: Some("Ethernet".into()),
                    gateway: Some("192.168.1.1".into()),
                    gateway6: None,
                })),
                dns_resolver: Some(Box::new(DnsResolverStatus {
                    enabled: true,
                    fake_ip: true,
                    ipv6: false,
                    respect_rules: true,
                    listen: vec![],
                    proxy_nameserver: vec![DnsServer {
                        address: "https://1.1.1.1/dns-query".into(),
                        transport: "DoH".into(),
                    }],
                    fallback: vec![DnsServer {
                        address: "tls://8.8.8.8".into(),
                        transport: "DoT".into(),
                    }],
                    direct_nameserver: vec![],
                    policy_count: 2,
                })),
                chains: Some(Box::new(ChainTelemetry {
                    connections: BTreeMap::new(),
                    previews,
                })),
                ..Default::default()
            }),
        }
    }

    fn render_buffer_text(app: &AppState, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render(app, frame, area);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..height {
            for x in 0..width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn renders_empty_stopped_server_and_online_states_without_panic() {
        let (mut app, _rx) = make_app();
        // 1) Empty state (no instances)
        let empty_text = render_buffer_text(&app, 80, 21);
        assert!(empty_text.contains("No proxy (Core) or server instances"));

        // 2) Stopped Core state
        app.apply_backend_event(BackendEvent::InstancesUpdated {
            rows: vec![core_row("main", None, 0)],
            details: HashMap::from([(
                "main".into(),
                InstanceDetails {
                    rules: 84,
                    outbound_count: 12,
                    ..Default::default()
                },
            )]),
        });
        let stopped_text = render_buffer_text(&app, 80, 21);
        assert!(stopped_text.contains("Core Standby"));
        assert!(stopped_text.contains("Start"));

        // 3) Server state (running)
        app.apply_backend_event(BackendEvent::InstancesUpdated {
            rows: vec![server_row("edge-srv", Some(9001), 3600)],
            details: HashMap::from([(
                "edge-srv".into(),
                InstanceDetails {
                    listeners: vec!["0.0.0.0:8443".into()],
                    server_status: Some(ServerSnapshot {
                        pid: 9001,
                        uptime_secs: "3600".into(),
                        active: "12".into(),
                        accepted: "450".into(),
                        rejected: "2".into(),
                        upload: "1.2 MiB".into(),
                        download: "4.5 MiB".into(),
                        listeners: vec!["0.0.0.0:8443".into()],
                    }),
                    ..Default::default()
                },
            )]),
        });
        app.active_instance = Some("edge-srv".into());
        app.monitor_snapshot = Some(MonitorSnapshot {
            cpu_percent: Some(3.4),
            memory_bytes: Some("16777216".into()),
            ..Default::default()
        });
        let srv_text = render_buffer_text(&app, 80, 21);
        assert!(srv_text.contains("Server Instance"));
        assert!(srv_text.contains("9001"));
        assert!(srv_text.contains("Logs"));

        // 4) Running Core with groups, nodes, sparklines, egress, DNS, exit probe
        app.apply_backend_event(BackendEvent::InstancesUpdated {
            rows: vec![core_row("main", Some(4210), 720), server_row("edge-srv", None, 0)],
            details: HashMap::new(),
        });
        app.active_instance = Some("main".into());
        app.apply_backend_event(BackendEvent::RuntimeUpdated {
            instance: "main".into(),
            view: Box::new(sample_runtime()),
        });
        app.up_bps = 245_760;
        app.down_bps = 1_572_864;
        app.up_history = VecDeque::from(vec![100, 300, 600, 1200, 900]);
        app.down_history = VecDeque::from(vec![400, 1200, 3600, 2400, 4800]);
        app.apply_backend_event(BackendEvent::ExitProbeFinished(ExitProbeResult {
            instance: "main".into(),
            outbound: "HK-01".into(),
            connect_ms: Some(42),
            elapsed_ms: 95,
            ip: Some("203.0.113.8".into()),
            error: None,
        }));

        let online_80 = render_buffer_text(&app, 80, 21);
        assert!(online_80.contains("Proxy Groups (3)"));
        assert!(online_80.contains("HK-01"));
        assert!(online_80.contains("42 ms"));
        assert!(online_80.contains("timeout"));
        assert!(online_80.contains("DoH/DoT"));
        assert!(online_80.contains("Fake-IP"));
        assert!(online_80.contains("203.0.113.8"));

        // Also render through full shell at narrow 80x24 and tiny sizes without panic
        for (w, h) in [(80, 24), (48, 12), (24, 8), (0, 0)] {
            let backend = TestBackend::new(w, h);
            let mut term = Terminal::new(backend).unwrap();
            term.draw(|f| crate::v2::render_app(&app, f)).unwrap();
        }
    }

    fn drain_rx(rx: &mut mpsc::UnboundedReceiver<UiCommand>) {
        while rx.try_recv().is_ok() {}
    }

    #[test]
    fn inline_filter_captures_global_keys_and_filters_nodes() {
        let (mut app, mut rx) = make_app();
        app.apply_backend_event(BackendEvent::InstancesUpdated {
            rows: vec![core_row("main", Some(4210), 60)],
            details: HashMap::new(),
        });
        app.apply_backend_event(BackendEvent::RuntimeUpdated {
            instance: "main".into(),
            view: Box::new(sample_runtime()),
        });
        drain_rx(&mut rx);

        let slash = shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        assert_eq!(slash, KeyOutcome::Handled);
        assert!(captures_text_input(&app));

        // Digits and global shell hotkeys must be captured by the filter input, not trigger shell actions.
        for ch in ['1', 'm', 's', 't', 'l', 'q', '?', ':'] {
            let out = shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
            assert_eq!(out, KeyOutcome::Handled);
        }
        assert_eq!(app.tab, WorkspaceTab::Control);
        assert!(!app.should_quit);
        assert!(app.modal.is_none());
        assert_eq!(app.control.filter.text, "1mstlq?:");
        assert!(rx.try_recv().is_err());

        // Clear via Esc, then filter specifically for "SG" and apply via Enter.
        shell::handle_key(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!captures_text_input(&app));
        assert!(app.control.filter.text.is_empty());

        shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('S'), KeyModifiers::NONE));
        shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('G'), KeyModifiers::NONE));
        shell::handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!captures_text_input(&app));
        assert_eq!(app.control.filter.text, "SG");

        // Enter selects the only matching filtered member "SG-02 新加坡".
        shell::handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let cmd = rx.try_recv().unwrap();
        assert!(matches!(
            cmd,
            UiCommand::SelectMember { ref group, ref member, .. }
            if group == "Proxy" && member == "SG-02 新加坡"
        ));
    }

    #[test]
    fn navigation_and_command_emissions_work_across_panes() {
        let (mut app, mut rx) = make_app();
        app.apply_backend_event(BackendEvent::InstancesUpdated {
            rows: vec![core_row("main", None, 0), core_row("backup", None, 0)],
            details: HashMap::new(),
        });
        drain_rx(&mut rx);
        assert_eq!(app.active_instance.as_deref(), Some("main"));

        // Stopped core: Enter starts active instance.
        assert_eq!(
            handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            KeyOutcome::Handled
        );
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::StartInstance { ref instance }) if instance == "main"
        ));

        // Bring core online with runtime snapshot.
        app.apply_backend_event(BackendEvent::InstancesUpdated {
            rows: vec![core_row("main", Some(4210), 120), core_row("backup", Some(11), 30)],
            details: HashMap::new(),
        });
        app.apply_backend_event(BackendEvent::RuntimeUpdated {
            instance: "main".into(),
            view: Box::new(sample_runtime()),
        });
        drain_rx(&mut rx);

        // Default focus is Groups; 'p' tests selected group ("Proxy").
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::TestGroup { ref group, .. }) if group == "Proxy"
        ));

        // Navigate down to AutoFast and test with 'u'.
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        assert_eq!(app.control.selected_group, 1);
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::TestGroup { ref group, .. }) if group == "AutoFast"
        ));

        // 'G' jumps to last group (RelayGroup) and 'c' resets custom relay chain.
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('G'), KeyModifiers::NONE));
        assert_eq!(app.control.selected_group, 2);
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::SetChain { ref group, members: None, .. }) if group == "RelayGroup"
        ));

        // 'g' returns to first group (Proxy); Right moves to Nodes; Down highlights SG-02; Enter selects it.
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
        assert_eq!(app.control.selected_group, 0);
        handle_key(&mut app, KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert_eq!(app.control.focused_pane, FocusPane::Nodes);
        handle_key(&mut app, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(app.control.selected_member, 1);

        // 'i' runs ExitProbe on highlighted member "SG-02 新加坡".
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::ExitProbe { ref outbound, ip: true, .. }) if outbound == "SG-02 新加坡"
        ));

        // Space selects highlighted member.
        handle_key(&mut app, KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::SelectMember { ref group, ref member, .. })
            if group == "Proxy" && member == "SG-02 新加坡"
        ));

        // 'S' updates subscriptions; 'r' reloads; 'R' restarts; 'x' stops.
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('S'), KeyModifiers::NONE));
        assert!(matches!(rx.try_recv(), Ok(UiCommand::UpdateSubscriptions { .. })));
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        assert!(matches!(rx.try_recv(), Ok(UiCommand::ReloadInstance { .. })));
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('R'), KeyModifiers::NONE));
        assert!(matches!(rx.try_recv(), Ok(UiCommand::RestartInstance { .. })));
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert!(matches!(rx.try_recv(), Ok(UiCommand::StopInstance { .. })));

        // Tab cycles Nodes -> Instances -> Groups -> Nodes.
        handle_key(&mut app, KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.control.focused_pane, FocusPane::Instances);
        handle_key(&mut app, KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.active_instance.as_deref(), Some("backup"));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::SelectInstance(ref name)) if name == "backup"
        ));
    }

    #[test]
    fn mouse_clicks_focus_select_groups_and_members_and_scroll() {
        let (mut app, mut rx) = make_app();
        app.apply_backend_event(BackendEvent::InstancesUpdated {
            rows: vec![core_row("main", Some(4210), 120), core_row("backup", None, 0)],
            details: HashMap::new(),
        });
        app.apply_backend_event(BackendEvent::RuntimeUpdated {
            instance: "main".into(),
            view: Box::new(sample_runtime()),
        });
        drain_rx(&mut rx);

        let area = Rect::new(0, 0, 100, 30);
        let geom = compute_geometry(&app, area);

        // Click second group row ("AutoFast").
        let group_hb = geom
            .hitboxes
            .iter()
            .find(|h| h.target == ClickTarget::SelectGroup(1))
            .expect("group 1 hitbox");
        assert!(handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: group_hb.rect.x,
                row: group_hb.rect.y,
                modifiers: KeyModifiers::NONE,
            },
            area,
        ));
        assert_eq!(app.control.focused_pane, FocusPane::Groups);
        assert_eq!(app.control.selected_group, 1);

        // Click back to group 0, then click second node row ("SG-02 新加坡").
        app.control.selected_group = 0;
        let geom2 = compute_geometry(&app, area);
        let member_hb = geom2
            .hitboxes
            .iter()
            .find(|h| h.target == ClickTarget::SelectMember(1))
            .expect("member 1 hitbox");
        assert!(handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: member_hb.rect.x,
                row: member_hb.rect.y,
                modifiers: KeyModifiers::NONE,
            },
            area,
        ));
        assert_eq!(app.control.focused_pane, FocusPane::Nodes);
        assert_eq!(app.control.selected_member, 1);
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::SelectMember { ref group, ref member, .. })
            if group == "Proxy" && member == "SG-02 新加坡"
        ));

        // Scroll down on nodes pane advances member selection.
        let nodes_rect = geom2.nodes_pane.expect("nodes pane");
        assert!(handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: nodes_rect.x + 2,
                row: nodes_rect.y + 4,
                modifiers: KeyModifiers::NONE,
            },
            area,
        ));
        assert_eq!(app.control.selected_member, 2);

        // Click Exit probe hitbox triggers ExitProbe.
        let probe_hb = geom2
            .hitboxes
            .iter()
            .find(|h| h.target == ClickTarget::ExitProbe)
            .expect("exit probe hitbox");
        assert!(handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: probe_hb.rect.x,
                row: probe_hb.rect.y,
                modifiers: KeyModifiers::NONE,
            },
            area,
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::ExitProbe { ip: true, .. })
        ));

        // Click backup instance chip switches active instance.
        let inst_hb = geom2
            .hitboxes
            .iter()
            .find(|h| h.target == ClickTarget::SelectInstance(1))
            .expect("instance 1 hitbox");
        assert!(handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: inst_hb.rect.x,
                row: inst_hb.rect.y,
                modifiers: KeyModifiers::NONE,
            },
            area,
        ));
        assert_eq!(app.active_instance.as_deref(), Some("backup"));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::SelectInstance(ref name)) if name == "backup"
        ));

        // Mono theme also renders cleanly.
        app.theme.toggle();
        let mono = render_buffer_text(&app, 80, 21);
        assert!(mono.contains("backup"));
    }

    #[test]
    fn non_relay_group_chain_note_and_server_shortcuts_behave_cleanly() {
        let (mut app, mut rx) = make_app();
        app.apply_backend_event(BackendEvent::InstancesUpdated {
            rows: vec![core_row("main", Some(4210), 60)],
            details: HashMap::new(),
        });
        app.apply_backend_event(BackendEvent::RuntimeUpdated {
            instance: "main".into(),
            view: Box::new(sample_runtime()),
        });
        drain_rx(&mut rx);

        // Group 0 ("Proxy") has no custom relay chain -> 'c' toggles chain note + toast.
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        assert_eq!(app.control.chain_note_group.as_deref(), Some("Proxy"));
        assert!(app.toast.is_some());
        assert!(rx.try_recv().is_err());

        // Switching to Server instance switches shortcuts and handles lifecycle keys.
        app.apply_backend_event(BackendEvent::InstancesUpdated {
            rows: vec![server_row("srv", Some(500), 10)],
            details: HashMap::new(),
        });
        drain_rx(&mut rx);
        assert_eq!(shortcuts(&app), SHORTCUTS_SERVER_EN);
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('S'), KeyModifiers::NONE));
        assert!(rx.try_recv().is_err());
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::StopInstance { ref instance }) if instance == "srv"
        ));
    }
}
