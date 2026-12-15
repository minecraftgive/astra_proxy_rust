pub use crate::client::nettools::*;
use crate::kit::tokens::{self, Role};
use crate::{i18n::t, tr};
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Wrap},
    Frame,
};

fn result_style(tone: OutputTone) -> Style {
    tokens::fg(match tone {
        OutputTone::Success => Role::Success,
        OutputTone::Warning => Role::Warning,
        OutputTone::Error => Role::Danger,
        OutputTone::Info => Role::Info,
        OutputTone::Muted => Role::TextMuted,
    })
}

fn chain_line(chain: &LiveChain) -> Line<'static> {
    let mut spans = vec![Span::styled(
        format!("{} ", t("Chain")),
        tokens::fg(Role::TextMuted),
    )];
    for (index, (label, tone)) in chain.steps().into_iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(" › ", tokens::fg(Role::TextFaint)));
        }
        spans.push(Span::styled(
            clean(&label),
            match tone {
                "warning" => tokens::fg(Role::Warning),
                "muted" => tokens::fg(Role::TextMuted),
                _ => tokens::fg(Role::Text).add_modifier(Modifier::BOLD),
            },
        ));
    }
    Line::from(spans)
}

pub(crate) fn render(view: &View, frame: &mut Frame<'_>, area: Rect) {
    let mut fields = view.fields();
    if !fields.is_empty() && area.height < fields.len() as u16 + 10 {
        fields = vec![fields
            .iter()
            .copied()
            .find(|field| *field == view.field)
            .unwrap_or(fields[0])];
    }
    let parts = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(fields.len() as u16 + 1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(area);
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(tr!("Network tools · {}", clean(&view.name))),
            chain_line(&view.live_chain()),
        ])
        .wrap(Wrap { trim: true })
        .block(
            Block::default()
                .borders(Borders::BOTTOM)
                .border_style(tokens::fg(Role::Line)),
        ),
        parts[0],
    );
    let lines: Vec<Line> = fields
        .iter()
        .map(|field| {
            let mut value = view.field_value(*field);
            if value.is_empty() {
                value = view.field_hint(*field).into();
            }
            if *field == Field::Egress && !view.egress_query.is_empty() {
                value.push_str(&format!("  /{}", view.egress_query));
            }
            if !field.editable() {
                value = format!("‹ {value} ›");
            }
            let selected = *field == view.field;
            Line::styled(
                format!(
                    "{} {:<12} {}",
                    if selected { ">" } else { " " },
                    t(field.label()),
                    clean(&value)
                ),
                if selected {
                    crate::theme::selected()
                } else {
                    Style::default()
                },
            )
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), parts[1]);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(tokens::fg(Role::Line))
        .title(t("Result"));
    let inner = block.inner(parts[2]);
    let width = inner.width.max(1) as usize;
    let mut rows: Vec<Line> = vec![];
    for strip in view.path_strips() {
        for row in &strip.rows {
            for text in wrap_lines(vec![row.text()], width) {
                rows.push(Line::styled(text, tokens::fg(Role::Info)));
            }
        }
        for attachment in &strip.attachments {
            rows.push(Line::styled(
                format!("{}: {}", t("Note"), clean(attachment)),
                tokens::fg(Role::TextMuted),
            ));
        }
    }
    for row in view.result_rows() {
        let style = result_style(row.tone);
        for text in wrap_lines(vec![row.text], width) {
            rows.push(Line::styled(text, style));
        }
    }
    let height = inner.height as usize;
    let skip = rows
        .len()
        .saturating_sub(height)
        .saturating_sub(view.scroll);
    frame.render_widget(block, parts[2]);
    frame.render_widget(
        Paragraph::new(rows.into_iter().skip(skip).take(height).collect::<Vec<_>>()),
        inner,
    );
    frame.render_widget(
        Paragraph::new(Line::from(crate::kit::theme::key_hints(t(
            "Enter run/cancel · ←→ switch · Ctrl-Y copy · Ctrl-E JSON · Ctrl-↑/↓ scroll · Esc back",
        )))),
        parts[3],
    );
}

#[cfg(test)]
#[path = "test/nettools_test.rs"]
mod tests;
