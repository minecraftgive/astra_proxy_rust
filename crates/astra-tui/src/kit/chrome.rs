//! Shared shell chrome: AppHeader, TabBar, Sidebar, Banner, and StatusBar (DESIGN.md §4 & §5.1).
use crate::client::layout::PageId;
use crate::kit::badge::{format_duration, format_rate, latency_span, status_dot, toggle_indicator};
use crate::kit::layout::Width;
use crate::kit::text;
use crate::kit::theme::{key_hints, key_hints_fit, Tone};
use crate::kit::tokens::{self, Role};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

/// Data model for the 1-row [`render_header`].
pub struct HeaderModel<'a> {
    pub profile_name: Option<&'a str>,
    pub state: Option<&'a str>,
    pub state_label: &'a str,
    pub uptime_secs: Option<u64>,
    pub mode_label: Option<&'a str>,
    pub sys_proxy: bool,
    pub tun: bool,
    pub allow_lan: bool,
    pub live: bool,
    pub up_rate: u64,
    pub down_rate: u64,
    pub active_conns: usize,
    pub exit_node: Option<&'a str>,
    pub exit_latency_ms: Option<u64>,
    pub paused: bool,
    pub direct_socket: Option<&'a str>,
    pub compact_page: Option<(usize, usize, &'a str)>,
}

/// Priority-dropping 1-row AppHeader (DESIGN.md §4):
/// `◆ Astra │ ● profile state uptime │ mode SYS TUN LAN     ↑ rate ↓ rate ⇄ conns │ exit 82ms`
/// Drops right-to-left by priority: exit -> toggles -> uptime -> conns.
pub fn render_header(f: &mut Frame<'_>, area: Rect, m: &HeaderModel<'_>) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let pal = tokens::active();
    let g = pal.glyphs();
    let bp = Width::of(area.width);
    let compact = bp == Width::Narrow;

    // Left anchor (always visible).
    let mut left: Vec<Span<'static>> = Vec::new();
    left.push(Span::styled(
        format!("{} ", g.brand),
        pal.fg(Role::Accent).add_modifier(Modifier::BOLD),
    ));
    if !compact {
        left.push(Span::styled(
            "Astra ",
            pal.fg(Role::Text).add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(sock) = m.direct_socket {
        let on_info = tokens::ActivePalette::on_tone_role(Role::Info);
        left.push(Span::styled(
            " DIRECT ",
            pal.style(on_info, Role::Info).add_modifier(Modifier::BOLD),
        ));
        left.push(Span::styled(
            format!(" {} ", text::truncate_middle(sock, 22)),
            pal.fg(Role::TextMuted),
        ));
    } else if let Some(name) = m.profile_name {
        let (dot, dot_role) = status_dot(m.state.unwrap_or("Stopped"));
        left.push(Span::styled(format!("{} ", g.vbar), pal.fg(Role::Line)));
        left.push(Span::styled(format!("{dot} "), pal.fg(dot_role)));
        left.push(Span::styled(
            format!("{} ", text::truncate_cells(name, 18, g.ellipsis)),
            pal.fg(Role::Text).add_modifier(Modifier::BOLD),
        ));
        if !compact {
            left.push(Span::styled(
                format!("{} ", m.state_label),
                pal.fg(dot_role),
            ));
        }
    } else {
        left.push(Span::styled(
            format!("{} {} {} ", g.vbar, g.stopped, g.dash),
            pal.fg(Role::TextFaint),
        ));
    }

    struct Seg {
        pri: u8, // 0 = never drop, higher drops first
        side_right: bool,
        spans: Vec<Span<'static>>,
    }
    let mut segs: Vec<Seg> = Vec::new();

    // Uptime (pri 3, non-compact)
    if m.live && !compact {
        if let Some(up) = m.uptime_secs {
            segs.push(Seg {
                pri: 3,
                side_right: false,
                spans: vec![Span::styled(
                    format!("{} ", format_duration(up)),
                    pal.fg(Role::TextFaint),
                )],
            });
        }
    }
    // Mode (pri 1)
    if let Some(mode) = m.mode_label {
        segs.push(Seg {
            pri: 1,
            side_right: false,
            spans: vec![
                Span::styled(format!("{} ", g.vbar), pal.fg(Role::Line)),
                Span::styled(
                    format!("{mode} "),
                    pal.fg(Role::Accent).add_modifier(Modifier::BOLD),
                ),
            ],
        });
    }
    // Toggles SYS TUN LAN (pri 4, non-compact)
    if !compact && (m.profile_name.is_some() || m.direct_socket.is_some()) {
        segs.push(Seg {
            pri: 4,
            side_right: false,
            spans: vec![
                toggle_indicator("SYS", m.sys_proxy),
                Span::raw(" "),
                toggle_indicator("TUN", m.tun),
                Span::raw(" "),
                toggle_indicator("LAN", m.allow_lan),
                Span::raw(" "),
            ],
        });
    }

    // Right side segments
    if m.paused {
        segs.push(Seg {
            pri: 2,
            side_right: true,
            spans: vec![Span::styled(
                format!("{} {} ", g.paused, crate::i18n::t("Paused")),
                pal.fg(Role::Warning).add_modifier(Modifier::BOLD),
            )],
        });
    }
    if m.live {
        segs.push(Seg {
            pri: 1,
            side_right: true,
            spans: vec![
                Span::styled(
                    format!("{} {} ", g.up, format_rate(m.up_rate, true)),
                    pal.fg(Role::Upload),
                ),
                Span::styled(
                    format!("{} {} ", g.down, format_rate(m.down_rate, true)),
                    pal.fg(Role::Download),
                ),
            ],
        });
        segs.push(Seg {
            pri: 2,
            side_right: true,
            spans: vec![Span::styled(
                format!("{} {} ", g.conns, m.active_conns),
                pal.fg(Role::TextMuted),
            )],
        });
        if !compact {
            if let Some(exit) = m.exit_node {
                let mut sp = vec![
                    Span::styled(format!("{} ", g.vbar), pal.fg(Role::Line)),
                    Span::styled(
                        format!("{} ", text::truncate_cells(exit, 16, g.ellipsis)),
                        pal.fg(Role::Text),
                    ),
                ];
                if let Some(ms) = m.exit_latency_ms {
                    sp.push(latency_span(Some(ms), false, false, ""));
                    sp.push(Span::raw(" "));
                }
                segs.push(Seg {
                    pri: 5,
                    side_right: true,
                    spans: sp,
                });
            }
        }
    }
    if compact {
        if let Some((idx, total, page_name)) = m.compact_page {
            segs.push(Seg {
                pri: 0,
                side_right: true,
                spans: vec![
                    Span::styled("‹ ", pal.fg(Role::TextFaint)),
                    Span::styled(
                        format!("{idx}/{total} {page_name}"),
                        pal.fg(Role::Accent).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(" ›", pal.fg(Role::TextFaint)),
                ],
            });
        }
    }

    let spans_w = |sp: &[Span<'static>]| -> usize { sp.iter().map(Span::width).sum() };
    let left_w = spans_w(&left);
    let max_w = area.width.saturating_sub(2) as usize;
    let mut active_flags = vec![true; segs.len()];

    loop {
        let total: usize = left_w
            + segs
                .iter()
                .enumerate()
                .filter(|(i, _)| active_flags[*i])
                .map(|(_, s)| spans_w(&s.spans))
                .sum::<usize>();
        if total < max_w {
            break;
        }
        let worst = segs
            .iter()
            .enumerate()
            .filter(|(i, s)| active_flags[*i] && s.pri > 0)
            .max_by_key(|(_, s)| s.pri)
            .map(|(i, _)| i);
        match worst {
            Some(i) => active_flags[i] = false,
            None => break,
        }
    }

    let mut left_all = left;
    let mut right_all: Vec<Span<'static>> = Vec::new();
    for (i, seg) in segs.into_iter().enumerate() {
        if !active_flags[i] {
            continue;
        }
        if seg.side_right {
            right_all.extend(seg.spans);
        } else {
            left_all.extend(seg.spans);
        }
    }

    let left_line = Line::from(left_all);
    let right_line = Line::from(right_all);
    let rw = (right_line.width() as u16).min(area.width);
    let lw = area.width.saturating_sub(rw + 1);
    if lw > 0 {
        f.render_widget(
            Paragraph::new(left_line),
            Rect::new(area.x + 1, area.y, lw.saturating_sub(1), 1),
        );
    }
    if rw > 0 {
        f.render_widget(
            Paragraph::new(right_line),
            Rect::new(area.right().saturating_sub(rw), area.y, rw, 1),
        );
    }
}

/// Entry rendered in the 1-row [`render_tab_bar`] or 20-col [`render_sidebar`].
pub struct NavItem {
    pub id: PageId,
    pub key: String,
    pub full_label: String,
    pub short_label: String,
    pub active: bool,
    pub dirty: bool,
    pub badge_count: Option<usize>,
    pub fail_count: usize,
    pub group: &'static str,
}

/// 1-row TabBar for standard (`80–119`) or forced-tabs mode with automatic `full -> short -> num` compaction.
pub fn render_tab_bar(
    f: &mut Frame<'_>,
    area: Rect,
    main_items: &[NavItem],
    settings_item: Option<&NavItem>,
) -> Vec<(Rect, PageId)> {
    if area.width == 0 || area.height == 0 {
        return Vec::new();
    }
    let pal = tokens::active();
    let g = pal.glyphs();
    let sel_st = pal
        .style(Role::OnAccent, Role::AccentBg)
        .add_modifier(Modifier::BOLD);
    let mut hits = Vec::new();

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        Full,
        Short,
        Num,
    }

    let make_label = |item: &NavItem, mode: Mode| -> String {
        let base = match mode {
            Mode::Full => format!("{} {}", item.key, item.full_label),
            Mode::Short => format!("{} {}", item.key, item.short_label),
            Mode::Num => {
                if item.active {
                    format!("{} {}", item.key, item.short_label)
                } else {
                    item.key.clone()
                }
            }
        };
        if item.dirty {
            format!("{base}{}", g.running)
        } else {
            base
        }
    };

    let chosen_mode = [Mode::Full, Mode::Short, Mode::Num]
        .into_iter()
        .find(|&mode| {
            let main_w: usize = main_items
                .iter()
                .map(|it| text::width(&make_label(it, mode)) + 2)
                .sum();
            let set_w = settings_item
                .map(|s| {
                    let sm = if mode == Mode::Num { Mode::Short } else { mode };
                    text::width(&make_label(s, sm)) + 2
                })
                .unwrap_or(0);
            main_w + set_w < area.width as usize
        })
        .unwrap_or(Mode::Num);

    let set_label = settings_item.map(|s| {
        let sm = if chosen_mode == Mode::Num {
            Mode::Short
        } else {
            chosen_mode
        };
        make_label(s, sm)
    });
    let set_w = set_label
        .as_ref()
        .map(|s| text::width(s) as u16 + 2)
        .unwrap_or(0);
    let left_limit = area.right().saturating_sub(set_w + 1);

    let mut cx = area.x + 1;
    for item in main_items {
        let label = make_label(item, chosen_mode);
        let lw = text::width(&label) as u16;
        if cx + lw > left_limit {
            break;
        }
        if item.active {
            let pill_x = cx.saturating_sub(1);
            let pill_w = (lw + 2).min(area.right().saturating_sub(pill_x));
            let rect = Rect::new(pill_x, area.y, pill_w, 1);
            let mut spans = vec![Span::styled(" ", sel_st)];
            if item.dirty {
                let without_dot = label.trim_end_matches(g.running);
                spans.push(Span::styled(without_dot.to_owned(), sel_st));
                spans.push(Span::styled(
                    g.running.to_owned(),
                    sel_st.patch(pal.fg(Role::Warning)),
                ));
            } else {
                spans.push(Span::styled(label, sel_st));
            }
            spans.push(Span::styled(" ", sel_st));
            f.render_widget(Paragraph::new(Line::from(spans)), rect);
            hits.push((rect, item.id));
        } else {
            let rect = Rect::new(cx, area.y, lw, 1);
            let mut spans = Vec::new();
            if let Some((k, rest)) = label.split_once(' ') {
                spans.push(Span::styled(k.to_owned(), pal.fg(Role::TextFaint)));
                if item.dirty {
                    let without_dot = rest.trim_end_matches(g.running);
                    spans.push(Span::styled(format!(" {without_dot}"), pal.fg(Role::TextMuted)));
                    spans.push(Span::styled(g.running.to_owned(), pal.fg(Role::Warning)));
                } else {
                    spans.push(Span::styled(format!(" {rest}"), pal.fg(Role::TextMuted)));
                }
            } else {
                spans.push(Span::styled(label, pal.fg(Role::TextFaint)));
            }
            f.render_widget(Paragraph::new(Line::from(spans)), rect);
            hits.push((rect, item.id));
        }
        cx = cx.saturating_add(lw + 2);
    }

    if let (Some(set_item), Some(label)) = (settings_item, set_label) {
        let lw = text::width(&label) as u16;
        let sx = area.right().saturating_sub(lw + 2);
        if sx >= area.x {
            let rect = Rect::new(sx, area.y, (lw + 2).min(area.right().saturating_sub(sx)), 1);
            if set_item.active {
                f.render_widget(
                    Paragraph::new(Span::styled(format!(" {label} "), sel_st)),
                    rect,
                );
            } else {
                let spans = if let Some((k, rest)) = label.split_once(' ') {
                    vec![
                        Span::raw(" "),
                        Span::styled(k.to_owned(), pal.fg(Role::TextFaint)),
                        Span::styled(format!(" {rest} "), pal.fg(Role::TextMuted)),
                    ]
                } else {
                    vec![Span::styled(format!(" {label} "), pal.fg(Role::TextMuted))]
                };
                f.render_widget(Paragraph::new(Line::from(spans)), rect);
            }
            hits.push((rect, set_item.id));
        }
    }

    hits
}

pub struct MiniProfileStatus<'a> {
    pub name: &'a str,
    pub state: &'a str,
    pub state_label: &'a str,
    pub uptime_secs: Option<u64>,
    pub mode_label: &'a str,
    pub takeover_tag: &'a str,
}

/// 20-col left Sidebar for wide terminals (`>= 120`) per DESIGN.md §4 & §5.1.
pub fn render_sidebar(
    f: &mut Frame<'_>,
    area: Rect,
    main_items: &[NavItem],
    settings_item: Option<&NavItem>,
    mini: Option<&MiniProfileStatus<'_>>,
) -> Vec<(Rect, PageId)> {
    if area.width < 10 || area.height < 4 {
        return Vec::new();
    }
    let pal = tokens::active();
    let g = pal.glyphs();
    let sel_st = pal
        .style(Role::OnAccent, Role::AccentBg)
        .add_modifier(Modifier::BOLD);
    let mut hits = Vec::new();

    // Right vertical divider in compact density (comfortable cards have their own left border).
    let inner_w = if !pal.density.is_comfortable() && area.width >= 12 {
        crate::kit::card::render_vdivider(f, area.right() - 1, area.y, area.height);
        area.width - 1
    } else {
        area.width
    };

    let show_groups = area.height >= 24;
    let mut cy = area.y;
    let mut last_group: Option<&str> = None;

    for item in main_items {
        if cy >= area.bottom() {
            break;
        }
        if show_groups && last_group != Some(item.group) {
            if last_group.is_some() && cy < area.bottom() {
                cy += 1;
            }
            if cy < area.bottom() {
                f.render_widget(
                    Paragraph::new(Span::styled(
                        text::truncate_cells(item.group, inner_w.saturating_sub(2) as usize, g.ellipsis),
                        pal.fg(Role::TextFaint).add_modifier(Modifier::BOLD),
                    )),
                    Rect::new(area.x + 1, cy, inner_w.saturating_sub(1), 1),
                );
                cy += 1;
            }
            last_group = Some(item.group);
        }
        if cy >= area.bottom() {
            break;
        }
        let row_rect = Rect::new(area.x, cy, inner_w, 1);
        render_sidebar_row(f, row_rect, item, sel_st);
        hits.push((row_rect, item.id));
        cy += 1;
    }

    if let Some(set_item) = settings_item {
        if cy + 1 < area.bottom() {
            cy += 1;
        }
        if cy < area.bottom() {
            let row_rect = Rect::new(area.x, cy, inner_w, 1);
            render_sidebar_row(f, row_rect, set_item, sel_st);
            hits.push((row_rect, set_item.id));
            cy += 1;
        }
    }

    // Bottom profile mini-status block when vertical space permits.
    if let Some(mini) = mini {
        let by = area.bottom().saturating_sub(4);
        if by > cy {
            let line = g.hbar.repeat(inner_w.saturating_sub(2) as usize);
            f.render_widget(
                Paragraph::new(Span::styled(line, pal.fg(Role::Line))),
                Rect::new(area.x + 1, by, inner_w.saturating_sub(2), 1),
            );
            let (dot, dot_role) = status_dot(mini.state);
            let w_avail = inner_w.saturating_sub(2) as usize;
            f.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(format!("{dot} "), pal.fg(dot_role)),
                    Span::styled(
                        text::truncate_cells(mini.name, w_avail.saturating_sub(2), g.ellipsis),
                        pal.fg(Role::Text).add_modifier(Modifier::BOLD),
                    ),
                ])),
                Rect::new(area.x + 1, by + 1, inner_w.saturating_sub(2), 1),
            );
            let mut st_spans = vec![Span::styled(
                format!("{} ", mini.state_label),
                pal.fg(dot_role),
            )];
            if let Some(up) = mini.uptime_secs {
                st_spans.push(Span::styled(format_duration(up), pal.fg(Role::TextFaint)));
            }
            f.render_widget(
                Paragraph::new(Line::from(st_spans)),
                Rect::new(area.x + 3, by + 2, inner_w.saturating_sub(3), 1),
            );
            let mut mode_spans = vec![Span::styled(mini.mode_label.to_owned(), pal.fg(Role::Accent))];
            if !mini.takeover_tag.is_empty() {
                mode_spans.push(Span::styled(
                    format!(" · {}", mini.takeover_tag),
                    pal.fg(Role::TextMuted),
                ));
            }
            f.render_widget(
                Paragraph::new(Line::from(mode_spans)),
                Rect::new(area.x + 3, by + 3, inner_w.saturating_sub(3), 1),
            );
        }
    }

    hits
}

fn render_sidebar_row(f: &mut Frame<'_>, rect: Rect, item: &NavItem, sel_st: Style) {
    let pal = tokens::active();
    let g = pal.glyphs();
    if item.active {
        f.render_widget(
            Paragraph::new(" ".repeat(rect.width as usize)).style(sel_st),
            rect,
        );
    }
    let key_st = if item.active {
        sel_st
    } else {
        pal.fg(Role::TextFaint)
    };
    let name_st = if item.active {
        sel_st
    } else {
        pal.fg(Role::Text)
    };
    let mut right_text = String::new();
    let mut right_role = Role::TextFaint;
    if item.dirty {
        right_text = g.running.to_owned();
        right_role = Role::Warning;
    } else if item.fail_count > 0 {
        right_text = format!("{}{}", g.fail, item.fail_count);
        right_role = Role::Danger;
    } else if let Some(n) = item.badge_count {
        right_text = n.to_string();
        right_role = Role::TextFaint;
    }
    let right_w = text::width(&right_text) as u16;
    let label_max = rect.width.saturating_sub(5 + right_w) as usize;
    let label = text::truncate_cells(&item.full_label, label_max, g.ellipsis);
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(format!(" {}", item.key), key_st),
            Span::styled("  ", name_st),
            Span::styled(label, name_st),
        ])),
        Rect::new(rect.x, rect.y, rect.width.saturating_sub(right_w + 1), 1),
    );
    if !right_text.is_empty() && right_w + 1 < rect.width {
        let rst = if item.active {
            if right_role == Role::Warning {
                sel_st.patch(pal.fg(Role::Warning))
            } else {
                sel_st
            }
        } else {
            pal.fg(right_role)
        };
        f.render_widget(
            Paragraph::new(Span::styled(right_text, rst)),
            Rect::new(rect.right().saturating_sub(right_w + 1), rect.y, right_w, 1),
        );
    }
}

/// 1-row banner under the header for offline/reconnecting/warning states (DESIGN.md §4).
pub fn render_banner(f: &mut Frame<'_>, area: Rect, tone: Tone, message: &str, action_hint: Option<&str>) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let pal = tokens::active();
    let bg_st = pal.bg(Role::SelSubtle);
    f.render_widget(
        Paragraph::new(" ".repeat(area.width as usize)).style(bg_st),
        area,
    );
    let mut spans = vec![
        Span::styled(
            format!(" {} ", tone.icon()),
            bg_st.patch(pal.fg(tone.role())).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            text::truncate_cells(
                message,
                area.width.saturating_sub(action_hint.map_or(4, |h| text::width(h) as u16 + 7)) as usize,
                pal.glyphs().ellipsis,
            ),
            bg_st.patch(pal.fg(Role::Text)),
        ),
    ];
    if let Some(hint) = action_hint {
        spans.push(Span::styled("  ", bg_st));
        for mut sp in key_hints(hint) {
            sp.style = sp.style.patch(bg_st);
            spans.push(sp);
        }
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Left-side payload of the 1-row bottom [`render_status_bar`].
pub enum StatusLeft<'a> {
    /// Active inline filter input (`/ query▏  Enter done · Esc clear`).
    Filter { query: &'a str },
    /// Transient toast notification (optionally with `u Undo`).
    Toast {
        tone: Tone,
        message: &'a str,
        undo: bool,
    },
    /// Rules dry-run impact bar while an unsaved routing draft exists.
    Impact {
        tone: Role,
        message: &'a str,
        keys: &'a str,
    },
    /// Default: `[focus]` chip + fitted context key hints.
    Hints {
        focus: &'a str,
        hints: &'a str,
        more: &'a str,
    },
}

/// 1-row bottom StatusBar (DESIGN.md §4). Returns clickable rect for running tasks badge if shown.
pub fn render_status_bar(
    f: &mut Frame<'_>,
    area: Rect,
    left: StatusLeft<'_>,
    running_tasks: usize,
    spinner: &str,
) -> Option<Rect> {
    if area.width == 0 || area.height == 0 {
        return None;
    }
    let pal = tokens::active();
    let g = pal.glyphs();

    let hide_global = matches!(left, StatusLeft::Impact { .. });
    let mut right_spans: Vec<Span<'static>> = Vec::new();
    let tasks_w = if running_tasks > 0 {
        let txt = format!("{spinner} {running_tasks} ");
        let w = text::width(&txt) as u16;
        right_spans.push(Span::styled(txt, pal.fg(Role::Accent)));
        w
    } else {
        0
    };
    if !hide_global {
        let global_hint = format!(
            ": {}  ? {} ",
            crate::i18n::t("Commands"),
            crate::i18n::t("Help")
        );
        right_spans.extend(key_hints(&global_hint));
    }
    let right_line = Line::from(right_spans);
    let rw = right_line.width() as u16;

    let show_right = rw > 0 && area.width > rw + 24;
    let task_hit = if show_right {
        let rx = area.right().saturating_sub(rw);
        f.render_widget(Paragraph::new(right_line), Rect::new(rx, area.y, rw, 1));
        (tasks_w > 0).then_some(Rect::new(rx, area.y, tasks_w, 1))
    } else {
        None
    };

    let lw = if show_right {
        area.width.saturating_sub(rw + 2)
    } else {
        area.width.saturating_sub(1)
    };
    if lw == 0 {
        return task_hit;
    }

    let left_area = Rect::new(area.x + 1, area.y, lw, 1);
    match left {
        StatusLeft::Filter { query } => {
            let mut spans = vec![
                Span::styled("/ ", pal.fg(Role::Accent).add_modifier(Modifier::BOLD)),
                Span::styled(
                    format!("{query}▏"),
                    pal.fg(Role::Text).add_modifier(Modifier::BOLD),
                ),
                Span::raw("  "),
            ];
            spans.extend(key_hints(crate::i18n::t("Enter done · Esc clear")));
            f.render_widget(Paragraph::new(Line::from(spans)), left_area);
        }
        StatusLeft::Toast {
            tone,
            message,
            undo,
        } => {
            let undo_str = if undo {
                format!(" · u {}", crate::i18n::t("Undo"))
            } else {
                String::new()
            };
            let msg_budget = (lw as usize).saturating_sub(text::width(&undo_str) + 3);
            let mut spans = vec![
                Span::styled(
                    format!("{} ", tone.icon()),
                    pal.fg(tone.role()).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    text::truncate_cells(message, msg_budget, g.ellipsis),
                    pal.fg(Role::Text),
                ),
            ];
            if undo {
                spans.push(Span::styled(" · ", pal.fg(Role::TextFaint)));
                spans.extend(key_hints(&format!("u {}", crate::i18n::t("Undo"))));
            }
            f.render_widget(Paragraph::new(Line::from(spans)), left_area);
        }
        StatusLeft::Impact {
            tone,
            message,
            keys,
        } => {
            let max_w = lw as usize;
            let sep_w = 3usize; // " · "
            let mut spans: Vec<Span<'static>> = Vec::new();
            let mut used = 0usize;

            // Fit whole message entries (" · "-separated); never cut inside an entry unless the very first exceeds max_w.
            let msg_parts: Vec<&str> = message.split(" · ").collect();
            for (idx, part) in msg_parts.iter().enumerate() {
                let pw = text::width(part);
                let needed = if idx == 0 { pw } else { sep_w + pw };
                if idx > 0 && used + needed > max_w {
                    break;
                }
                if idx > 0 {
                    spans.push(Span::styled(" · ", pal.fg(Role::TextFaint)));
                    used += sep_w;
                }
                let txt = if idx == 0 && pw > max_w {
                    text::truncate_cells(part, max_w, g.ellipsis)
                } else {
                    (*part).to_owned()
                };
                used += text::width(&txt);
                spans.push(Span::styled(
                    txt,
                    pal.fg(tone).add_modifier(Modifier::BOLD),
                ));
            }

            // Append whole key-hint entries while they fit cleanly.
            for entry in keys.split(" · ").filter(|s| !s.is_empty()) {
                let ew = text::width(entry);
                if used + sep_w + ew > max_w {
                    break;
                }
                spans.push(Span::styled(" · ", pal.fg(Role::TextFaint)));
                spans.extend(key_hints(entry));
                used += sep_w + ew;
            }
            f.render_widget(Paragraph::new(Line::from(spans)), left_area);
        }
        StatusLeft::Hints { focus, hints, more } => {
            let chip = vec![
                Span::styled("[", pal.fg(Role::TextFaint)),
                Span::styled(focus.to_owned(), pal.fg(Role::TextMuted)),
                Span::styled("] ", pal.fg(Role::TextFaint)),
            ];
            let chip_w: usize = chip.iter().map(Span::width).sum();
            let mut spans = Vec::new();
            if (lw as usize) > chip_w + 8 {
                spans.extend(chip);
                let rem = (lw as usize).saturating_sub(chip_w);
                spans.extend(key_hints_fit(hints, rem, more));
            } else {
                spans.extend(key_hints_fit(hints, lw as usize, more));
            }
            f.render_widget(Paragraph::new(Line::from(spans)), left_area);
        }
    }

    task_hit
}
