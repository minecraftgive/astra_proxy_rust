pub use crate::client::explanation::*;
use crate::i18n::t;
use ratatui::{
    layout::Rect,
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
    Frame,
};
pub(crate) fn render(view: &View, frame: &mut Frame<'_>, area: Rect) {
    let lines = view.lines();
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(lines.join("\n"))
            .wrap(Wrap { trim: false })
            .scroll((view.scroll, 0))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(t("Route explanation"))
                    .title_bottom(t("↑↓ scroll · Esc close")),
            ),
        area,
    );
}

#[cfg(test)]
#[path = "test/explanation_test.rs"]
mod tests;
