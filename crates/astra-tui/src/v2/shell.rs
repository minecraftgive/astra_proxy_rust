//! Top-level Astra TUI v2 shell: min-size guard, 2-row header, workspace dispatch, bottom bar, and mouse hitboxes.
use crate::v2::{
    action::{KeyOutcome, UiCommand, WorkspaceTab},
    i18n::tr,
    modals,
    state::AppState,
    theme::{format_rate, truncate_display},
    ws_control, ws_logs, ws_profiles, ws_routing, ws_settings, ws_traffic,
};
use astra_model::{runtime::Mode, CoreKind};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeaderTarget {
    CycleInstance,
    SetMode(Mode),
    ToggleSysProxy,
    ToggleTun,
    ToggleLan,
    SelectTab(WorkspaceTab),
    ToggleLang,
    ToggleTheme,
    OpenHelp,
}

struct HeaderHitbox {
    rect: Rect,
    target: HeaderTarget,
}

pub fn active_ws_captures_text_input(app: &AppState) -> bool {
    match app.tab {
        WorkspaceTab::Control => ws_control::captures_text_input(app),
        WorkspaceTab::Traffic => ws_traffic::captures_text_input(app),
        WorkspaceTab::Routing => ws_routing::captures_text_input(app),
        WorkspaceTab::Profiles => ws_profiles::captures_text_input(app),
        WorkspaceTab::Logs => ws_logs::captures_text_input(app),
        WorkspaceTab::Settings => ws_settings::captures_text_input(app),
    }
}

pub fn active_ws_shortcuts(app: &AppState) -> &'static [(&'static str, &'static str)] {
    match app.tab {
        WorkspaceTab::Control => ws_control::shortcuts(app),
        WorkspaceTab::Traffic => ws_traffic::shortcuts(app),
        WorkspaceTab::Routing => ws_routing::shortcuts(app),
        WorkspaceTab::Profiles => ws_profiles::shortcuts(app),
        WorkspaceTab::Logs => ws_logs::shortcuts(app),
        WorkspaceTab::Settings => ws_settings::shortcuts(app),
    }
}

fn active_ws_render(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    match app.tab {
        WorkspaceTab::Control => ws_control::render(app, frame, area),
        WorkspaceTab::Traffic => ws_traffic::render(app, frame, area),
        WorkspaceTab::Routing => ws_routing::render(app, frame, area),
        WorkspaceTab::Profiles => ws_profiles::render(app, frame, area),
        WorkspaceTab::Logs => ws_logs::render(app, frame, area),
        WorkspaceTab::Settings => ws_settings::render(app, frame, area),
    }
}

fn active_ws_handle_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    match app.tab {
        WorkspaceTab::Control => ws_control::handle_key(app, key),
        WorkspaceTab::Traffic => ws_traffic::handle_key(app, key),
        WorkspaceTab::Routing => ws_routing::handle_key(app, key),
        WorkspaceTab::Profiles => ws_profiles::handle_key(app, key),
        WorkspaceTab::Logs => ws_logs::handle_key(app, key),
        WorkspaceTab::Settings => ws_settings::handle_key(app, key),
    }
}

fn active_ws_handle_mouse(app: &mut AppState, mouse: MouseEvent, area: Rect) -> bool {
    match app.tab {
        WorkspaceTab::Control => ws_control::handle_mouse(app, mouse, area),
        WorkspaceTab::Traffic => ws_traffic::handle_mouse(app, mouse, area),
        WorkspaceTab::Routing => ws_routing::handle_mouse(app, mouse, area),
        WorkspaceTab::Profiles => ws_profiles::handle_mouse(app, mouse, area),
        WorkspaceTab::Logs => ws_logs::handle_mouse(app, mouse, area),
        WorkspaceTab::Settings => ws_settings::handle_mouse(app, mouse, area),
    }
}

pub fn render(app: &AppState, frame: &mut Frame<'_>) {
    let area = frame.area();
    frame.render_widget(
        ratatui::widgets::Block::default().style(app.theme.bg_style()),
        area,
    );

    if area.width < 48 || area.height < 12 {
        render_too_small(app, frame, area);
        if app.modal.is_some() {
            modals::render(app, frame, area);
        }
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(area);

    render_header(app, frame, chunks[0]);
    active_ws_render(app, frame, chunks[1]);
    render_footer(app, frame, chunks[2]);

    if app.modal.is_some() {
        modals::render(app, frame, area);
    }
}

fn render_too_small(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    let l = app.lang;
    let msg = format!(
        "{} ({}x{}, min 48x12)",
        tr(l, "终端窗口过小", "Terminal too small"),
        area.width,
        area.height
    );
    let y = area.y.saturating_add(area.height / 2);
    let text = truncate_display(&msg, area.width as usize);
    let line_rect = Rect::new(area.x, y, area.width, area.height.saturating_sub(y - area.y).min(1));
    if line_rect.width > 0 && line_rect.height > 0 {
        frame.render_widget(
            Paragraph::new(Line::styled(text, app.theme.warning_style())),
            line_rect,
        );
    }
}

fn push_header_span(
    text: String,
    style: ratatui::style::Style,
    target: Option<HeaderTarget>,
    x: &mut u16,
    y: u16,
    max_x: u16,
    spans: &mut Vec<Span<'static>>,
    hitboxes: &mut Vec<HeaderHitbox>,
) {
    let w = crate::v2::theme::display_width(&text) as u16;
    if x.saturating_add(w) > max_x {
        let avail = max_x.saturating_sub(*x) as usize;
        if avail == 0 {
            return;
        }
        let clipped = truncate_display(&text, avail);
        let cw = crate::v2::theme::display_width(&clipped) as u16;
        if let Some(tg) = target {
            hitboxes.push(HeaderHitbox {
                rect: Rect::new(*x, y, cw, 1),
                target: tg,
            });
        }
        *x = x.saturating_add(cw);
        spans.push(Span::styled(clipped, style));
        return;
    }
    if let Some(tg) = target {
        hitboxes.push(HeaderHitbox {
            rect: Rect::new(*x, y, w, 1),
            target: tg,
        });
    }
    *x = x.saturating_add(w);
    spans.push(Span::styled(text, style));
}

fn build_header(app: &AppState, area: Rect) -> (Line<'static>, Line<'static>, Vec<HeaderHitbox>) {
    let t = &app.theme;
    let l = app.lang;
    let mut hitboxes = Vec::new();

    // Row 1: Brand + Active Instance + Mode segmented pill + SysProxy/TUN/LAN + Right telemetry
    let mut row1_spans: Vec<Span<'static>> = Vec::new();
    let mut x1 = area.x;
    let max_x1 = area.x.saturating_add(area.width);

    push_header_span(" ASTRA ".into(), t.accent_style(), None, &mut x1, area.y, max_x1, &mut row1_spans, &mut hitboxes);
    push_header_span(" ".into(), t.bg_style(), None, &mut x1, area.y, max_x1, &mut row1_spans, &mut hitboxes);

    let inst_name = app.active_instance_name().unwrap_or("-");
    let (inst_dot, inst_style) = if !app.manager_online {
        ("!", t.warning_style())
    } else if app.is_running() {
        ("●", t.badge_running())
    } else {
        ("○", t.badge_stopped())
    };
    let inst_label = format!(
        " {inst_dot} {} ",
        truncate_display(inst_name, 16)
    );
    push_header_span(inst_label, inst_style, Some(HeaderTarget::CycleInstance), &mut x1, area.y, max_x1, &mut row1_spans, &mut hitboxes);

    let snap = app.snapshot();
    let is_core = app.active_kind().is_none_or(|k| k == CoreKind::Core);

    if is_core {
        push_header_span(" ".into(), t.bg_style(), None, &mut x1, area.y, max_x1, &mut row1_spans, &mut hitboxes);
        let cur_mode = snap.map(|s| s.mode);
        let modes = [
            (Mode::Rule, tr(l, "规则", "Rule")),
            (Mode::Global, tr(l, "全局", "Global")),
            (Mode::Direct, tr(l, "直连", "Direct")),
        ];
        for (idx, (mode, label)) in modes.into_iter().enumerate() {
            if idx > 0 {
                push_header_span("│".into(), t.muted_style(), None, &mut x1, area.y, max_x1, &mut row1_spans, &mut hitboxes);
            }
            let active = cur_mode == Some(mode);
            push_header_span(
                format!(" {label} "),
                t.pill_style(active),
                Some(HeaderTarget::SetMode(mode)),
                &mut x1,
                area.y,
                max_x1,
                &mut row1_spans,
                &mut hitboxes,
            );
        }

        push_header_span(" ".into(), t.bg_style(), None, &mut x1, area.y, max_x1, &mut row1_spans, &mut hitboxes);
        let sp_on = snap.is_some_and(|s| s.system_proxy);
        let tun_on = snap.is_some_and(|s| s.tun);
        let lan_on = snap.is_some_and(|s| s.allow_lan);

        let sp_label = format!(
            " {} {} ",
            tr(l, "代理", "Sys"),
            if sp_on { "●" } else { "○" }
        );
        push_header_span(sp_label, t.pill_style(sp_on), Some(HeaderTarget::ToggleSysProxy), &mut x1, area.y, max_x1, &mut row1_spans, &mut hitboxes);
        push_header_span(" ".into(), t.bg_style(), None, &mut x1, area.y, max_x1, &mut row1_spans, &mut hitboxes);

        let tun_label = format!(" TUN {} ", if tun_on { "●" } else { "○" });
        push_header_span(tun_label, t.pill_style(tun_on), Some(HeaderTarget::ToggleTun), &mut x1, area.y, max_x1, &mut row1_spans, &mut hitboxes);
        push_header_span(" ".into(), t.bg_style(), None, &mut x1, area.y, max_x1, &mut row1_spans, &mut hitboxes);

        let lan_label = format!(" LAN {} ", if lan_on { "●" } else { "○" });
        push_header_span(lan_label, t.pill_style(lan_on), Some(HeaderTarget::ToggleLan), &mut x1, area.y, max_x1, &mut row1_spans, &mut hitboxes);
    }

    // Right-aligned live telemetry (only if remaining space allows)
    let egress = app
        .telemetry()
        .and_then(|tel| tel.egress.as_deref())
        .and_then(|e| e.friendly_name.as_deref().or(e.interface.as_deref()));
    let exit_str = app.last_exit_probe.as_ref().and_then(|p| {
        p.connect_ms
            .map(|ms| format!("{}:{ms}ms", p.ip.as_deref().unwrap_or(&p.outbound)))
    });
    let conns = snap.map_or(0, |s| s.active);
    let mut right_parts = Vec::new();
    if let Some(eg) = egress {
        right_parts.push(truncate_display(eg, 12));
    }
    if let Some(ex) = exit_str {
        right_parts.push(truncate_display(&ex, 22));
    }
    right_parts.push(format!(
        "↑{} ↓{}",
        format_rate(app.up_bps),
        format_rate(app.down_bps)
    ));
    right_parts.push(format!("C:{conns}"));
    let right_text = format!(" {} ", right_parts.join(" · "));
    let avail_right = max_x1.saturating_sub(x1) as usize;
    if avail_right >= 12 {
        let fitted = truncate_display(&right_text, avail_right);
        let rw = crate::v2::theme::display_width(&fitted) as u16;
        let pad = avail_right.saturating_sub(rw as usize);
        if pad > 0 {
            row1_spans.push(Span::styled(" ".repeat(pad), t.bg_style()));
        }
        row1_spans.push(Span::styled(fitted, t.muted_style()));
    }

    // Row 2: 6 clickable workspace tabs + right language/theme/help pills
    let y2 = area.y.saturating_add(1);
    let mut row2_spans: Vec<Span<'static>> = Vec::new();
    let mut x2 = area.x;
    let max_x2 = area.x.saturating_add(area.width);

    push_header_span(" ".into(), t.surface_style(), None, &mut x2, y2, max_x2, &mut row2_spans, &mut hitboxes);
    for tab in WorkspaceTab::ALL {
        let active = app.tab == tab;
        let label = format!(" {} {} ", tab.index() + 1, tab.label(l));
        push_header_span(label, t.pill_style(active), Some(HeaderTarget::SelectTab(tab)), &mut x2, y2, max_x2, &mut row2_spans, &mut hitboxes);
        push_header_span(" ".into(), t.surface_style(), None, &mut x2, y2, max_x2, &mut row2_spans, &mut hitboxes);
    }

    let lang_pill = format!(" {} ", app.lang.short_label());
    let theme_pill = format!(" {} ", if t.is_mono() { "Mono" } else { "Dark" });
    let help_pill = " ? ".to_owned();
    let right_w = crate::v2::theme::display_width(&lang_pill)
        + 1
        + crate::v2::theme::display_width(&theme_pill)
        + 1
        + crate::v2::theme::display_width(&help_pill);
    let avail2 = max_x2.saturating_sub(x2) as usize;
    if avail2 >= right_w {
        let pad = avail2 - right_w;
        if pad > 0 {
            push_header_span(" ".repeat(pad), t.surface_style(), None, &mut x2, y2, max_x2, &mut row2_spans, &mut hitboxes);
        }
        push_header_span(lang_pill, t.surface_alt_style(), Some(HeaderTarget::ToggleLang), &mut x2, y2, max_x2, &mut row2_spans, &mut hitboxes);
        push_header_span(" ".into(), t.surface_style(), None, &mut x2, y2, max_x2, &mut row2_spans, &mut hitboxes);
        push_header_span(theme_pill, t.surface_alt_style(), Some(HeaderTarget::ToggleTheme), &mut x2, y2, max_x2, &mut row2_spans, &mut hitboxes);
        push_header_span(" ".into(), t.surface_style(), None, &mut x2, y2, max_x2, &mut row2_spans, &mut hitboxes);
        push_header_span(help_pill, t.surface_alt_style(), Some(HeaderTarget::OpenHelp), &mut x2, y2, max_x2, &mut row2_spans, &mut hitboxes);
    } else if avail2 > 0 {
        push_header_span(" ".repeat(avail2), t.surface_style(), None, &mut x2, y2, max_x2, &mut row2_spans, &mut hitboxes);
    }

    (Line::from(row1_spans), Line::from(row2_spans), hitboxes)
}

fn render_header(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    let (line1, line2, _) = build_header(app, area);
    let r1 = Rect::new(area.x, area.y, area.width, 1);
    let r2 = Rect::new(area.x, area.y.saturating_add(1), area.width, 1);
    frame.render_widget(Paragraph::new(line1).style(app.theme.bg_style()), r1);
    frame.render_widget(Paragraph::new(line2).style(app.theme.surface_style()), r2);
}

fn render_footer(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    let t = &app.theme;
    let l = app.lang;

    let left_span = if let Some(toast) = &app.toast {
        let style = if toast.ok {
            t.success_style()
        } else {
            t.danger_style()
        };
        let icon = if toast.ok { "✓" } else { "!" };
        Span::styled(format!(" {icon} {}", toast.message), style)
    } else if let Some(busy) = &app.busy_label {
        Span::styled(format!(" {} {busy}", app.spinner_char()), t.accent_style())
    } else if !app.manager_online {
        let detail = app.manager_error.as_deref().unwrap_or("");
        let label = if detail.is_empty() {
            format!(" ! {}", tr(l, "管理器已断开", "Manager disconnected"))
        } else {
            format!(
                " ! {}: {detail}",
                tr(l, "管理器已断开", "Manager disconnected")
            )
        };
        Span::styled(label, t.warning_style())
    } else if let Some(err) = &app.core_error {
        Span::styled(format!(" ! {err}"), t.warning_style())
    } else if app.is_running() {
        Span::styled(
            format!(" ● {}", tr(l, "核心在线", "Core online")),
            t.success_style(),
        )
    } else {
        Span::styled(
            format!(" ○ {}", tr(l, "已停止", "Stopped")),
            t.muted_style(),
        )
    };

    let mut shortcut_parts: Vec<String> = active_ws_shortcuts(app)
        .iter()
        .map(|(k, desc)| format!("{k} {desc}"))
        .collect();
    shortcut_parts.push(tr(l, ": 命令", ": Palette").into());
    shortcut_parts.push(tr(l, "? 帮助", "? Help").into());
    shortcut_parts.push(tr(l, "q 退出", "q Quit").into());
    let right_text = format!(" {} ", shortcut_parts.join(" · "));

    let width = area.width as usize;
    let right_w = crate::v2::theme::display_width(&right_text);
    let left_max = if width > right_w + 4 {
        width - right_w
    } else {
        width / 2
    };
    let left_text = truncate_display(left_span.content.as_ref(), left_max);
    let left_w = crate::v2::theme::display_width(&left_text);
    let rem = width.saturating_sub(left_w);
    let fitted_right = truncate_display(&right_text, rem);
    let rw = crate::v2::theme::display_width(&fitted_right);
    let pad = rem.saturating_sub(rw);

    let line = Line::from(vec![
        Span::styled(left_text, left_span.style),
        Span::styled(" ".repeat(pad), t.surface_style()),
        Span::styled(fitted_right, t.muted_style()),
    ]);
    frame.render_widget(Paragraph::new(line).style(t.surface_style()), area);
}

pub fn handle_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        app.cancel_pending_elevation();
        app.should_quit = true;
        return KeyOutcome::Quit;
    }

    if app.modal.is_some() {
        return modals::handle_key(app, key);
    }

    if active_ws_captures_text_input(app) {
        return active_ws_handle_key(app, key);
    }

    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('p') {
        app.open_palette();
        return KeyOutcome::Handled;
    }

    if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
        match key.code {
            KeyCode::Char(c) if ('1'..='6').contains(&c) => {
                if let Some(tab) = WorkspaceTab::from_digit(c) {
                    app.switch_tab(tab);
                    return KeyOutcome::Handled;
                }
            }
            KeyCode::Char('m') => {
                cycle_mode(app);
                return KeyOutcome::Handled;
            }
            KeyCode::Char('s') => {
                toggle_system_proxy(app);
                return KeyOutcome::Handled;
            }
            KeyCode::Char('t') => {
                toggle_tun(app);
                return KeyOutcome::Handled;
            }
            KeyCode::Char('l') => {
                toggle_allow_lan(app);
                return KeyOutcome::Handled;
            }
            KeyCode::Char('?') => {
                app.open_help();
                return KeyOutcome::Handled;
            }
            KeyCode::Char(':') => {
                app.open_palette();
                return KeyOutcome::Handled;
            }
            KeyCode::Char('q') => {
                app.cancel_pending_elevation();
                app.should_quit = true;
                return KeyOutcome::Quit;
            }
            _ => {}
        }
    }

    active_ws_handle_key(app, key)
}

pub fn handle_paste(app: &mut AppState, text: &str) -> KeyOutcome {
    if text.is_empty() {
        return KeyOutcome::Ignored;
    }
    if app.modal.is_some() {
        return modals::handle_paste(app, text);
    }
    if !active_ws_captures_text_input(app) {
        return KeyOutcome::Ignored;
    }
    match app.tab {
        WorkspaceTab::Control => ws_control::paste_text(app, text),
        WorkspaceTab::Traffic => ws_traffic::paste_text(app, text),
        WorkspaceTab::Routing => ws_routing::paste_text(app, text),
        WorkspaceTab::Profiles => ws_profiles::paste_text(app, text),
        WorkspaceTab::Logs => ws_logs::paste_text(app, text),
        WorkspaceTab::Settings => ws_settings::paste_text(app, text),
    }
    KeyOutcome::Handled
}

pub fn handle_mouse(app: &mut AppState, mouse: MouseEvent, area: Rect) -> bool {
    if area.width < 48 || area.height < 12 {
        return false;
    }
    if app.modal.is_some() {
        return modals::handle_mouse(app, mouse, area);
    }

    let header_rect = Rect::new(area.x, area.y, area.width, 2);
    let body_rect = Rect::new(
        area.x,
        area.y.saturating_add(2),
        area.width,
        area.height.saturating_sub(3),
    );

    if mouse.row < area.y.saturating_add(2) {
        if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
            let (_, _, hitboxes) = build_header(app, header_rect);
            for hb in hitboxes {
                if mouse.column >= hb.rect.x
                    && mouse.column < hb.rect.x.saturating_add(hb.rect.width)
                    && mouse.row == hb.rect.y
                {
                    handle_header_click(app, hb.target);
                    return true;
                }
            }
        }
        return false;
    }

    if mouse.row >= body_rect.y && mouse.row < body_rect.y.saturating_add(body_rect.height) {
        return active_ws_handle_mouse(app, mouse, body_rect);
    }

    false
}

fn handle_header_click(app: &mut AppState, target: HeaderTarget) {
    match target {
        HeaderTarget::CycleInstance => {
            if app.instances.len() > 1 {
                let cur = app
                    .active_instance
                    .as_deref()
                    .and_then(|name| app.instances.iter().position(|r| r.instance.name == name))
                    .unwrap_or(0);
                let next = (cur + 1) % app.instances.len();
                let next_name = app.instances[next].instance.name.clone();
                app.select_instance(next_name);
            } else {
                app.switch_tab(WorkspaceTab::Profiles);
            }
        }
        HeaderTarget::SetMode(mode) => set_mode(app, mode),
        HeaderTarget::ToggleSysProxy => toggle_system_proxy(app),
        HeaderTarget::ToggleTun => toggle_tun(app),
        HeaderTarget::ToggleLan => toggle_allow_lan(app),
        HeaderTarget::SelectTab(tab) => app.switch_tab(tab),
        HeaderTarget::ToggleLang => app.toggle_lang(),
        HeaderTarget::ToggleTheme => app.toggle_theme(),
        HeaderTarget::OpenHelp => app.open_help(),
    }
}

fn require_running_core(app: &mut AppState) -> Option<String> {
    if !app.is_core_running() {
        app.set_toast(
            false,
            tr(
                app.lang,
                "请先启动一个 Core 代理实例",
                "Start a Core proxy instance first",
            ),
        );
        return None;
    }
    app.active_instance_name().map(str::to_owned)
}

fn cycle_mode(app: &mut AppState) {
    let Some(instance) = require_running_core(app) else {
        return;
    };
    let cur = app.snapshot().map(|s| s.mode).unwrap_or(Mode::Rule);
    let next = match cur {
        Mode::Rule => Mode::Global,
        Mode::Global => Mode::Direct,
        Mode::Direct => Mode::Rule,
    };
    app.send(UiCommand::SetMode {
        instance,
        mode: next,
    });
}

fn set_mode(app: &mut AppState, mode: Mode) {
    let Some(instance) = require_running_core(app) else {
        return;
    };
    app.send(UiCommand::SetMode { instance, mode });
}

fn toggle_system_proxy(app: &mut AppState) {
    let Some(instance) = require_running_core(app) else {
        return;
    };
    let enabled = !app.snapshot().is_some_and(|s| s.system_proxy);
    app.send(UiCommand::SetSystemProxy { instance, enabled });
}

fn toggle_tun(app: &mut AppState) {
    let Some(instance) = require_running_core(app) else {
        return;
    };
    let enabled = !app.snapshot().is_some_and(|s| s.tun);
    app.send(UiCommand::SetTun { instance, enabled });
}

fn toggle_allow_lan(app: &mut AppState) {
    let Some(instance) = require_running_core(app) else {
        return;
    };
    let enabled = !app.snapshot().is_some_and(|s| s.allow_lan);
    app.send(UiCommand::SetAllowLan { instance, enabled });
}
