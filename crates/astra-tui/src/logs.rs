pub use crate::client::logs::*;
use crate::kit::tokens::{self, Role};
use crate::protocol::*;
use crate::{i18n::t, tr};
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    text::Line,
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap},
    Frame,
};

#[cfg(test)]
pub(crate) fn test_screen(viewer: &Viewer, width: u16, height: u16) -> String {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| render(viewer, frame, frame.area()))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>()
}

/// Borderless embedded log view for rendering inside a `Card` or drawer (no nested borders per DESIGN.md §0.4).
pub(crate) fn render_embedded(viewer: &Viewer, frame: &mut Frame<'_>, area: Rect) {
    if area.width < 4 || area.height < 2 {
        return;
    }
    let pal = tokens::active();
    let g = pal.glyphs();
    let body_h = area.height.saturating_sub(1);
    let log_area = Rect::new(area.x, area.y, area.width, body_h);
    let foot_area = Rect::new(area.x, area.y + body_h, area.width, 1);

    let visible = viewer.visible();
    let height = body_h as usize;
    viewer.viewport_height.set(height.max(1));
    viewer.viewport_width.set(area.width.max(1));
    let top = if viewer.settings.follow {
        viewer.display_len().saturating_sub(height)
    } else {
        viewer.top.min(viewer.display_len().saturating_sub(1))
    };
    let mut skip = 0;
    let mut offset = top;
    while skip < visible.len() && offset >= viewer.row_count(visible[skip]) {
        offset -= viewer.row_count(visible[skip]);
        skip += 1;
    }
    let lines: Vec<Line> = visible
        .iter()
        .skip(skip)
        .take(height)
        .map(|line| {
            let role = match line.level {
                Some(LogLevel::Error) => Role::Danger,
                Some(LogLevel::Warn) => Role::Warning,
                Some(LogLevel::Debug | LogLevel::Trace) => Role::TextMuted,
                Some(LogLevel::Route) => Role::Info,
                _ => Role::Text,
            };
            let mut spans = vec![ratatui::text::Span::raw(" ")];
            spans.extend(crate::theme::mark_matches(
                &line.text,
                &viewer.settings.search,
                tokens::fg(role),
            ));
            Line::from(spans)
        })
        .collect();

    let paragraph = Paragraph::new(lines);
    let paragraph = if viewer.settings.wrap {
        paragraph
            .wrap(Wrap { trim: false })
            .scroll((offset.min(u16::MAX as usize) as u16, 0))
    } else {
        paragraph.scroll((0, viewer.horizontal))
    };
    frame.render_widget(paragraph, log_area);

    // Compact 1-row footer inside card
    let wrap_lbl = t(if viewer.settings.wrap { "On" } else { "Off" });
    let foot_text = format!(
        " {}/{} · {} {} · {}: {} · {}",
        visible.len(),
        viewer.records.len(),
        viewer.status,
        if viewer.paused() {
            format!("· {}", t("Paused"))
        } else {
            String::new()
        },
        t("Log wrap"),
        wrap_lbl,
        viewer.source.display()
    );
    frame.render_widget(
        Paragraph::new(crate::kit::text::truncate_cells(
            &foot_text,
            foot_area.width as usize,
            g.ellipsis,
        ))
        .style(pal.fg(Role::TextFaint)),
        foot_area,
    );

    render_popups(viewer, frame, area);
}

fn render_popups(viewer: &Viewer, frame: &mut Frame<'_>, area: Rect) {
    match &viewer.settings.mode {
        Mode::Filter(input) | Mode::Search(input) | Mode::MemoryLimit(input) => {
            let label = match viewer.settings.mode {
                Mode::Filter(_) => t("过滤：仅显示含关键词的行"),
                Mode::Search(_) => t("搜索：高亮关键词，n/N 跳转"),
                _ => t("In-memory log lines · 1–100000"),
            };
            let popup = Rect {
                x: area.x + 1,
                y: area.y + area.height / 3,
                width: area.width.saturating_sub(2),
                height: 5.min(area.height),
            };
            frame.render_widget(Clear, popup);
            frame.render_widget(
                Paragraph::new(tr!("> {}▏\nEnter 应用 · Esc 取消 · Ctrl-U 清空", input)).block(
                    Block::default()
                        .title(label)
                        .borders(Borders::ALL)
                        .border_style(tokens::fg(Role::Accent)),
                ),
                popup,
            );
        }
        Mode::DisplayLevel(selected) | Mode::CaptureLevel(selected) => {
            let display = matches!(viewer.settings.mode, Mode::DisplayLevel(_));
            let mut choices = Vec::new();
            if display {
                choices.push(t("全部（包含无级别日志）").to_owned());
            }
            choices.extend(LogLevel::ALL.iter().map(|level| {
                if display {
                    tr!("{} 及以上", level.as_str().to_uppercase())
                } else {
                    level.as_str().to_uppercase()
                }
            }));
            let popup = Rect {
                x: area.x + 1,
                y: area.y + area.height.saturating_sub(9) / 2,
                width: area.width.saturating_sub(2),
                height: 9.min(area.height),
            };
            frame.render_widget(Clear, popup);
            let mut state = ListState::default().with_selected(Some(*selected));
            frame.render_stateful_widget(
                List::new(choices.into_iter().map(ListItem::new))
                    .highlight_symbol("› ")
                    .highlight_style(crate::theme::selected())
                    .block(
                        Block::default()
                            .title(if display {
                                t("显示级别 · ↑↓ 选择 · Enter 应用")
                            } else {
                                t("core 记录级别 · 即时生效 · Enter 应用")
                            })
                            .borders(Borders::ALL)
                            .border_style(tokens::fg(Role::Accent)),
                    ),
                popup,
                &mut state,
            );
        }
        Mode::Session(selected) => {
            let choices = viewer.session_choices();
            let height = (choices.len() as u16 + 2).clamp(3, 12).min(area.height);
            let popup = Rect {
                x: area.x + 1,
                y: area.y + area.height.saturating_sub(height) / 2,
                width: area.width.saturating_sub(2),
                height,
            };
            frame.render_widget(Clear, popup);
            let mut state = ListState::default().with_selected(Some(*selected));
            frame.render_stateful_widget(
                List::new(choices.into_iter().map(ListItem::new))
                    .highlight_symbol("› ")
                    .highlight_style(crate::theme::selected())
                    .block(
                        Block::default()
                            .title(t("日志会话 · ↑↓ 选择 · Enter 打开 · Esc 取消"))
                            .borders(Borders::ALL)
                            .border_style(tokens::fg(Role::Accent)),
                    ),
                popup,
                &mut state,
            );
        }
        Mode::Browse => {}
    }
}

#[allow(dead_code)]
pub(crate) fn render(viewer: &Viewer, frame: &mut Frame<'_>, area: Rect) {
    let parts = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(2), Constraint::Length(8)])
        .split(area);
    let visible = viewer.visible();
    let height = parts[0]
        .height
        .saturating_sub(2 + u16::from(viewer.settings.follow)) as usize;
    viewer.viewport_height.set(height.max(1));
    viewer
        .viewport_width
        .set(parts[0].width.saturating_sub(2).max(1));
    let top = if viewer.settings.follow {
        viewer.display_len().saturating_sub(height)
    } else {
        viewer.top.min(viewer.display_len().saturating_sub(1))
    };
    let mut skip = 0;
    let mut offset = top;
    while skip < visible.len() && offset >= viewer.row_count(visible[skip]) {
        offset -= viewer.row_count(visible[skip]);
        skip += 1;
    }
    let lines: Vec<Line> = visible
        .iter()
        .skip(skip)
        .take(height)
        .map(|line| {
            let role = match line.level {
                Some(LogLevel::Error) => Role::Danger,
                Some(LogLevel::Warn) => Role::Warning,
                Some(LogLevel::Debug | LogLevel::Trace) => Role::TextMuted,
                Some(LogLevel::Route) => Role::Info,
                _ => Role::Text,
            };
            Line::from(crate::theme::mark_matches(
                &line.text,
                &viewer.settings.search,
                tokens::fg(role),
            ))
        })
        .collect();
    let follow = if viewer.paused() {
        t("显示已暂停 · 后台仍更新 · Space 恢复")
    } else if viewer.settings.follow {
        t("跟随")
    } else {
        t("暂停跟随")
    };
    let display = viewer
        .settings
        .min_level
        .map(|l| format!("{}+", l.as_str()))
        .unwrap_or(t("全部").into());
    let title = if viewer.capture_supported {
        tr!(
            "实时日志 · {} · {} · 显示 {} · 记录 {}",
            viewer.name,
            follow,
            display,
            viewer.capture_level.as_str()
        )
    } else {
        format!(
            "{} · {} · {} · {} {}",
            t("Logs"),
            viewer.name,
            follow,
            t("Filter"),
            display
        )
    };
    let paragraph = Paragraph::new(lines).block(
        Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(tokens::fg(Role::Line)),
    );
    let paragraph = if viewer.settings.wrap {
        paragraph
            .wrap(Wrap { trim: false })
            .scroll((offset.min(u16::MAX as usize) as u16, 0))
    } else {
        paragraph.scroll((0, viewer.horizontal))
    };
    frame.render_widget(paragraph, parts[0]);
    if viewer.settings.follow && parts[0].height > 2 && parts[0].width > 2 {
        let marker = Rect::new(parts[0].x + 1, parts[0].bottom() - 2, parts[0].width - 2, 1);
        frame.render_widget(
            Block::default().style(tokens::bg(Role::SelSubtle)),
            marker,
        );
    }
    let status = tr!(
        "{}\n{}/{} lines · limit {} · released {}\n过滤: {}\n搜索: {}\nLocal log: {}",
        format!(
            "{} · {}{}",
            viewer.frozen.as_ref().map_or_else(
                || viewer.status.clone(),
                |(_, stamp)| format!("{} · {} {stamp}", viewer.status, t("Paused"))
            ),
            viewer.session_label(),
            if viewer.sessions.len() > 1 {
                " · s"
            } else {
                ""
            }
        ),
        visible.len(),
        viewer.records.len(),
        viewer.settings.memory_lines,
        viewer.dropped,
        viewer.settings.filter,
        viewer.settings.search,
        viewer.source.display()
    );
    frame.render_widget(
        Paragraph::new(format!(
            "{}\n{}: {}",
            status,
            t("Log wrap"),
            t(if viewer.settings.wrap { "On" } else { "Off" })
        ))
        .wrap(Wrap { trim: false })
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(tokens::fg(Role::Line))
                .title_bottom(Line::from(crate::theme::key_hints(t(
                    "m memory limit · End bottom / follow",
                )))),
        ),
        parts[1],
    );
    match &viewer.settings.mode {
        Mode::Filter(input) | Mode::Search(input) | Mode::MemoryLimit(input) => {
            let label = match viewer.settings.mode {
                Mode::Filter(_) => t("过滤：仅显示含关键词的行"),
                Mode::Search(_) => t("搜索：高亮关键词，n/N 跳转"),
                _ => t("In-memory log lines · 1–100000"),
            };
            let popup = Rect {
                x: area.x + 1,
                y: area.y + area.height / 3,
                width: area.width.saturating_sub(2),
                height: 5.min(area.height),
            };
            frame.render_widget(Clear, popup);
            frame.render_widget(
                Paragraph::new(tr!("> {}▏\nEnter 应用 · Esc 取消 · Ctrl-U 清空", input)).block(
                    Block::default()
                        .title(label)
                        .borders(Borders::ALL)
                        .border_style(tokens::fg(Role::Accent)),
                ),
                popup,
            );
        }
        Mode::DisplayLevel(selected) | Mode::CaptureLevel(selected) => {
            let display = matches!(viewer.settings.mode, Mode::DisplayLevel(_));
            let mut choices = Vec::new();
            if display {
                choices.push(t("全部（包含无级别日志）").to_owned());
            }
            choices.extend(LogLevel::ALL.iter().map(|level| {
                if display {
                    tr!("{} 及以上", level.as_str().to_uppercase())
                } else {
                    level.as_str().to_uppercase()
                }
            }));
            let popup = Rect {
                x: area.x + 1,
                y: area.y + area.height.saturating_sub(9) / 2,
                width: area.width.saturating_sub(2),
                height: 9.min(area.height),
            };
            frame.render_widget(Clear, popup);
            let mut state = ListState::default().with_selected(Some(*selected));
            frame.render_stateful_widget(
                List::new(choices.into_iter().map(ListItem::new))
                    .highlight_symbol("› ")
                    .highlight_style(crate::theme::selected())
                    .block(
                        Block::default()
                            .title(if display {
                                t("显示级别 · ↑↓ 选择 · Enter 应用")
                            } else {
                                t("core 记录级别 · 即时生效 · Enter 应用")
                            })
                            .borders(Borders::ALL)
                            .border_style(tokens::fg(Role::Accent)),
                    ),
                popup,
                &mut state,
            );
        }
        Mode::Session(selected) => {
            let choices = viewer.session_choices();
            let height = (choices.len() as u16 + 2).clamp(3, 12).min(area.height);
            let popup = Rect {
                x: area.x + 1,
                y: area.y + area.height.saturating_sub(height) / 2,
                width: area.width.saturating_sub(2),
                height,
            };
            frame.render_widget(Clear, popup);
            let mut state = ListState::default().with_selected(Some(*selected));
            frame.render_stateful_widget(
                List::new(choices.into_iter().map(ListItem::new))
                    .highlight_symbol("› ")
                    .highlight_style(crate::theme::selected())
                    .block(
                        Block::default()
                            .title(t("日志会话 · ↑↓ 选择 · Enter 打开 · Esc 取消"))
                            .borders(Borders::ALL)
                            .border_style(tokens::fg(Role::Accent)),
                    ),
                popup,
                &mut state,
            );
        }
        Mode::Browse => {}
    }
}

#[cfg(test)]
#[path = "test/logs_test.rs"]
mod tests;
