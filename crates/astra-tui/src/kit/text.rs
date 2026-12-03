//! Display-cell operations preserve grapheme clusters and use Ratatui's width model.
use ratatui::text::Line;
use unicode_segmentation::UnicodeSegmentation;

pub fn width(text: &str) -> usize {
    Line::from(text).width()
}

pub fn truncate_cells(text: &str, columns: usize, ellipsis: &str) -> String {
    if width(text) <= columns {
        return text.to_owned();
    }
    let suffix = if width(ellipsis) <= columns {
        ellipsis
    } else {
        ""
    };
    let limit = columns.saturating_sub(width(suffix));
    let mut output = String::new();
    let mut used = 0;
    for grapheme in text.graphemes(true) {
        let cells = width(grapheme);
        if used + cells > limit {
            break;
        }
        output.push_str(grapheme);
        used += cells;
    }
    output.push_str(suffix);
    output
}

pub fn pad_cells(text: &str, columns: usize) -> String {
    format!("{text}{}", " ".repeat(columns.saturating_sub(width(text))))
}

pub fn fit_column(text: &str, columns: usize) -> String {
    pad_cells(&truncate_cells(text, columns, "…"), columns)
}

/// Truncates `text` in the middle with `…` so both ends stay visible, preserving grapheme clusters.
pub fn truncate_middle(text: &str, columns: usize) -> String {
    if width(text) <= columns {
        return text.to_owned();
    }
    if columns == 0 {
        return String::new();
    }
    let ellipsis = "…";
    let ellipsis_width = width(ellipsis);
    if columns <= ellipsis_width {
        return ellipsis.to_owned();
    }
    let budget = columns - ellipsis_width;
    let graphemes: Vec<(&str, usize)> = text.graphemes(true).map(|g| (g, width(g))).collect();
    let left_target = budget / 2;
    let mut left_end = 0;
    let mut left_used = 0;
    while left_end < graphemes.len() && left_used + graphemes[left_end].1 <= left_target {
        left_used += graphemes[left_end].1;
        left_end += 1;
    }
    let right_budget = budget - left_used;
    let mut right_start = graphemes.len();
    let mut right_used = 0;
    while right_start > left_end && right_used + graphemes[right_start - 1].1 <= right_budget {
        right_start -= 1;
        right_used += graphemes[right_start].1;
    }
    // Use any remaining slack (e.g. when a 2-cell right grapheme couldn't fit) on the left.
    while left_end < right_start && left_used + right_used + graphemes[left_end].1 <= budget {
        left_used += graphemes[left_end].1;
        left_end += 1;
    }
    let mut output = String::with_capacity(text.len().min(columns * 4));
    for (g, _) in &graphemes[..left_end] {
        output.push_str(g);
    }
    output.push_str(ellipsis);
    for (g, _) in &graphemes[right_start..] {
        output.push_str(g);
    }
    output
}

#[cfg(test)]
#[path = "test/text_test.rs"]
mod tests;
