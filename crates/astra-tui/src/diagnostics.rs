pub use crate::client::diagnostics::*;
use crate::kit::tokens::{self, Role};
use crate::{i18n::t, tr};
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    widgets::{Block, Borders, Cell, Paragraph, Row, Table},
    Frame,
};
use std::time::Instant;

pub(crate) fn render(view: &View, frame: &mut Frame<'_>, area: Rect) {
    if let Some(tools) = &view.tools {
        frame.render_widget(ratatui::widgets::Clear, area);
        crate::nettools::render(tools, frame, area);
        return;
    }
    let parts = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(1),
            Constraint::Length(3),
            Constraint::Length(2),
        ])
        .split(area);
    frame.render_widget(
        Paragraph::new(tr!("Connectivity / Exit IP · {}", clean(&view.name))).block(
            Block::default()
                .borders(Borders::BOTTOM)
                .border_style(tokens::fg(Role::Line))
                .title(t("Node tests")),
        ),
        parts[0],
    );
    let visible = parts[1].height.saturating_sub(1).max(1) as usize;
    let offset = view.cursor.saturating_sub(visible.saturating_sub(1));
    let rows = view
        .targets
        .iter()
        .enumerate()
        .skip(offset)
        .take(visible)
        .map(|(index, tag)| {
            let probe = view
                .report
                .as_ref()
                .and_then(|r| r.probes.iter().find(|p| &p.outbound == tag));
            let name = format!(
                "{} {} {}",
                if index == view.cursor { ">" } else { " " },
                if view.checked.contains(tag) {
                    "[x]"
                } else {
                    "[ ]"
                },
                clean(tag)
            );
            let latency_ms = probe
                .and_then(|p| p.connect_ms)
                .or_else(|| view.tcp.get(tag).copied());
            let latency = latency_ms
                .map(|ms| format!("{ms} ms"))
                .unwrap_or_else(|| "—".into());
            let latency_style = match latency_ms {
                Some(ms) => tokens::fg(
                    crate::kit::badge::LatencyTier::from_ms(Some(ms), false, false).role(),
                ),
                None => tokens::fg(Role::TextMuted),
            };
            let state = if let Some(p) = probe {
                t(if p.connect_ms.is_some() {
                    "Connected"
                } else {
                    "Connection failed"
                })
            } else if view.receiver.is_some() && !view.loading && view.submitted.contains(tag) {
                if view.tcp.contains_key(tag) {
                    t("Querying exit IP…")
                } else if view.active.contains(tag) {
                    t("Testing…")
                } else {
                    t("Queued")
                }
            } else {
                "—"
            };
            let ip = probe
                .and_then(|p| p.ip)
                .map(|ip| ip.to_string())
                .unwrap_or_else(|| "—".into());
            Row::new([
                Cell::from(name),
                Cell::from(latency).style(latency_style),
                Cell::from(state),
                Cell::from(ip),
            ])
            .height(1)
            .style(if index == view.cursor {
                crate::theme::selected()
            } else {
                Style::default()
            })
        });
    let table = Table::new(
        rows,
        [
            Constraint::Percentage(42),
            Constraint::Length(12),
            Constraint::Length(16),
            Constraint::Min(10),
        ],
    )
    .header(
        Row::new([t("Node"), t("TCP latency"), t("Connectivity"), t("Exit IP")])
            .style(tokens::fg(Role::TextMuted).add_modifier(Modifier::BOLD)),
    );
    frame.render_widget(table, parts[1]);
    let completed = view.report.as_ref().map_or(0, |r| r.probes.len());
    let progress = view.started.map(|start| {
        tr!(
            "Progress {}/{} · Running {} · Queued {} · {}s",
            completed,
            view.submitted.len(),
            view.active.len(),
            view.submitted
                .len()
                .saturating_sub(completed + view.active.len()),
            view.finished
                .unwrap_or_else(Instant::now)
                .duration_since(start)
                .as_secs()
        )
    });
    let status = if let Some(error) = &view.error {
        format!("{}\n{}", progress.as_deref().unwrap_or(""), clean(error))
    } else if view.loading {
        t("Loading nodes…").into()
    } else {
        let note = view
            .report
            .as_ref()
            .map(|r| {
                t(if r.running_config {
                    "Using running configuration"
                } else {
                    "Using saved configuration · instance stopped"
                })
            })
            .unwrap_or(t("Select nodes, then press Enter to test"));
        let error = view
            .targets
            .get(view.cursor)
            .and_then(|tag| {
                view.report
                    .as_ref()?
                    .probes
                    .iter()
                    .find(|p| &p.outbound == tag)
            })
            .and_then(|p| p.error.as_deref())
            .map(clean)
            .unwrap_or_default();
        format!(
            "{}\n{error}",
            progress.unwrap_or_else(|| format!(
                "{note}  ({}/{})",
                view.checked.len(),
                view.targets.len()
            ))
        )
    };
    frame.render_widget(
        Paragraph::new(status).block(
            Block::default()
                .borders(Borders::TOP)
                .border_style(tokens::fg(Role::Line)),
        ),
        parts[2],
    );
    frame.render_widget(
        Paragraph::new(t(
            "↑↓ select · Space toggle · a all/none · c clear\nEnter/t test selected · x stop · n network tools · Esc back",
        ))
        .style(tokens::fg(Role::TextMuted)),
        parts[3],
    );
}

#[cfg(test)]
#[path = "test/diagnostics_test.rs"]
mod tests;
