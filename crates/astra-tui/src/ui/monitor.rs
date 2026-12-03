//! Terminal monitor view over the shared sampling model.
use super::*;
#[cfg(test)]
use crate::client::monitor::rates;
pub use crate::client::monitor::View;
use crate::client::monitor::{bytes, mean_duration_ms, number, trend, LIMIT};
#[cfg(test)]
use astra_ipc::management::v2::MonitorSnapshot;
use ratatui::{layout::Rect, style::Modifier};

fn format_sampled_at(sampled_at_ms: &str) -> String {
    sampled_at_ms
        .parse::<i64>()
        .ok()
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| "—".into())
}

fn combine_columns(left: Line<'static>, right: Line<'static>, left_width: usize) -> Line<'static> {
    let used = left.width();
    let mut spans = left.spans;
    let gap = left_width.saturating_sub(used).max(2);
    spans.push(Span::raw(" ".repeat(gap)));
    spans.extend(right.spans);
    Line::from(spans)
}

pub(super) fn render(view: &View, f: &mut Frame<'_>, area: Rect) -> u16 {
    let muted = Style::default().fg(dashboard::MUTED);
    let section = Style::default()
        .fg(dashboard::MUTED)
        .add_modifier(Modifier::BOLD);
    let inner_width = area.width.saturating_sub(2) as usize;
    let wide = crate::kit::layout::Width::of(area.width) == crate::kit::layout::Width::Wide;
    let mut lines = vec![
        Line::styled(
            t("Selected PID only; children excluded. CPU 100% = one logical core."),
            muted,
        ),
        Line::styled(
            t("Network counters cover this core's forwarded traffic, not the host network."),
            muted,
        ),
        Line::raw(""),
        Line::styled(t("Now").to_owned(), section),
    ];
    if let Some(sample) = view.samples.back() {
        let s = &sample.snapshot;
        let pid = s
            .pid
            .map(|pid| pid.to_string())
            .unwrap_or_else(|| "—".into());
        let uptime = number(&s.uptime_secs)
            .map(shell::duration)
            .unwrap_or_else(|| "—".into());
        let sampled_at = format_sampled_at(&s.sampled_at_ms);
        let cpu = s
            .cpu_percent
            .filter(|v| v.is_finite())
            .map(|v| format!("{v:.1}%"))
            .unwrap_or_else(|| "—".into());
        let rss = bytes(s.memory_bytes.as_deref().and_then(number).map(|n| n as f64));
        let vmem = bytes(
            s.virtual_memory_bytes
                .as_deref()
                .and_then(number)
                .map(|n| n as f64),
        );
        let up_rate = format!("{}/s", bytes(sample.rates[0]));
        let down_rate = format!("{}/s", bytes(sample.rates[1]));
        let active_total = format!(
            "{} / {}",
            s.active_connections
                .map(|n| n.to_string())
                .unwrap_or_else(|| "—".into()),
            s.total_connections.as_deref().unwrap_or("—"),
        );
        let up_total = bytes(s.upload_bytes.as_deref().and_then(number).map(|n| n as f64));
        let down_total = bytes(
            s.download_bytes
                .as_deref()
                .and_then(number)
                .map(|n| n as f64),
        );

        let left_items: Vec<(String, Vec<Span<'static>>)> = vec![
            ("PID".into(), vec![Span::raw(pid)]),
            (t("Uptime").into(), vec![Span::raw(uptime)]),
            (t("Sampled at").into(), vec![Span::raw(sampled_at)]),
            (
                format!("↑ {}", t("Upload")),
                vec![Span::styled(
                    up_rate,
                    Style::default().fg(crate::kit::theme::UPLOAD),
                )],
            ),
            (
                format!("{} / {}", t("Active"), t("Total")),
                vec![Span::raw(active_total)],
            ),
        ];
        let right_items: Vec<(String, Vec<Span<'static>>)> = vec![
            ("CPU".into(), vec![Span::raw(cpu)]),
            ("RSS".into(), vec![Span::raw(rss)]),
            (t("Virtual memory").into(), vec![Span::raw(vmem)]),
            (
                format!("↓ {}", t("Download")),
                vec![Span::styled(
                    down_rate,
                    Style::default().fg(crate::kit::theme::DOWNLOAD),
                )],
            ),
            (
                t("Cumulative traffic").into(),
                vec![
                    Span::styled(
                        format!("↑ {up_total}"),
                        Style::default().fg(crate::kit::theme::UPLOAD),
                    ),
                    Span::raw("  "),
                    Span::styled(
                        format!("↓ {down_total}"),
                        Style::default().fg(crate::kit::theme::DOWNLOAD),
                    ),
                ],
            ),
        ];
        if wide {
            let left_label_width = left_items
                .iter()
                .map(|(label, _)| crate::kit::text::width(label))
                .max()
                .unwrap_or(0)
                + 2;
            let right_label_width = right_items
                .iter()
                .map(|(label, _)| crate::kit::text::width(label))
                .max()
                .unwrap_or(0)
                + 2;
            let col_width = (inner_width / 2).max(left_label_width + 12);
            for ((left_label, left_val), (right_label, right_val)) in
                left_items.into_iter().zip(right_items)
            {
                let left_line =
                    crate::kit::widgets::key_value(&left_label, left_val, left_label_width);
                let right_line =
                    crate::kit::widgets::key_value(&right_label, right_val, right_label_width);
                lines.push(combine_columns(left_line, right_line, col_width));
            }
        } else {
            let label_width = left_items
                .iter()
                .chain(right_items.iter())
                .map(|(label, _)| crate::kit::text::width(label))
                .max()
                .unwrap_or(0)
                + 2;
            for (label, value) in left_items.into_iter().chain(right_items) {
                lines.push(crate::kit::widgets::key_value(&label, value, label_width));
            }
        }
    } else {
        lines.push(Line::styled(
            t("Waiting for monitor sample").to_owned(),
            muted,
        ));
    }
    lines.push(Line::raw(""));
    if let Some(error) = &view.error {
        lines.push(Line::styled(
            format!(
                "{}: {error}",
                t("Sample failed; displayed values may be stale")
            ),
            Style::default().fg(Color::Yellow),
        ));
    }
    let width = area.width.saturating_sub(13) as usize;
    lines.push(Line::from(vec![
        Span::styled(
            format!("{} · {}/{}", t("Recent samples"), view.samples.len(), LIMIT),
            section,
        ),
        Span::styled(
            format!(" · {}", t("Each row uses its own scale; · = unavailable")),
            muted,
        ),
    ]));
    for (label, color, values) in [
        (
            "CPU",
            Color::Cyan,
            view.samples
                .iter()
                .map(|s| s.snapshot.cpu_percent)
                .collect::<Vec<_>>(),
        ),
        (
            "RSS",
            Color::Green,
            view.samples
                .iter()
                .map(|s| {
                    s.snapshot
                        .memory_bytes
                        .as_deref()
                        .and_then(number)
                        .map(|n| n as f64)
                })
                .collect(),
        ),
        (
            "↑ B/s",
            crate::kit::theme::UPLOAD,
            view.samples.iter().map(|s| s.rates[0]).collect(),
        ),
        (
            "↓ B/s",
            crate::kit::theme::DOWNLOAD,
            view.samples.iter().map(|s| s.rates[1]).collect(),
        ),
    ] {
        lines.push(Line::from(vec![
            Span::styled(crate::kit::text::pad_cells(label, 7), muted),
            Span::raw(" "),
            Span::styled(trend(&values, width), Style::default().fg(color)),
        ]));
    }
    lines.push(Line::raw(""));
    lines.push(Line::styled(
        t("— = unavailable or waiting for a second sample"),
        muted,
    ));
    lines.push(Line::raw(""));
    if let Some(internal) = view
        .samples
        .back()
        .and_then(|s| s.snapshot.internal.as_ref())
    {
        lines.push(Line::styled(
            format!(
                "{} · {}",
                t("Core internal metrics · epoch"),
                internal.epoch
            ),
            section,
        ));
        for metric in &internal.metrics {
            let kind = match metric.kind {
                astra_model::monitor::MetricKind::Counter => t("Counter"),
                astra_model::monitor::MetricKind::Gauge => t("Gauge"),
            };
            let mean = if metric.name.ends_with(".duration_us") && metric.unit == "us" {
                format!(
                    " · {} {}",
                    t("Mean since epoch"),
                    mean_duration_ms(metric, &internal.metrics).unwrap_or_else(|| "—".into())
                )
            } else {
                String::new()
            };
            lines.push(Line::from(vec![
                Span::raw(format!("{} = ", metric.name)),
                Span::styled(
                    format!("{} {}", metric.value, metric.unit),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!(" · {kind} · {}{mean}", metric.description), muted),
            ]));
        }
    } else {
        lines.push(Line::styled(t("Core internal metrics unavailable"), muted));
    }
    let mut title_spans = vec![Span::styled(
        format!(" {} · {} ", t("Monitor"), view.name),
        crate::kit::theme::panel_title(true),
    )];
    if view.paused {
        title_spans.push(crate::kit::widgets::badge(
            t("Paused"),
            crate::theme::Tone::Warning,
        ));
        title_spans.push(Span::raw(" "));
    } else {
        title_spans.push(Span::styled(
            format!("· {} ", t("Sampling every second")),
            muted,
        ));
    }
    let hints = crate::kit::theme::key_hints_fit(
        &format!(
            " {} ",
            t("Space pause/resume · c clear · ↑↓ / PgUp/Dn scroll · Esc / F9 close")
        ),
        inner_width,
        t("F1 more"),
    );
    let block = crate::kit::Panel::new(Line::from(title_spans))
        .focused(true)
        .hints(Line::from(hints))
        .block();
    let content = Paragraph::new(lines).wrap(Wrap { trim: false });
    let max_scroll = content
        .line_count(area.width.saturating_sub(2).max(1))
        .saturating_sub(area.height.saturating_sub(2) as usize)
        .min(u16::MAX as usize) as u16;
    f.render_widget(Clear, area);
    f.render_widget(
        content
            .scroll((view.scroll.min(max_scroll), 0))
            .block(block),
        area,
    );
    max_scroll
}

#[cfg(test)]
#[path = "../test/ui_monitor_test.rs"]
mod tests;
