//! Application state mapping; visual styles live in `crate::kit::theme`.
pub use crate::kit::theme::{
    key_hints, key_hints_fit, mark_matches, matched, selected, selected_inactive,
    selected_keep_colors, Tone, BLUE, MUTED,
};
use crate::kit::theme::{FRESH_BG, FRESH_SELECTED_BG};
use ratatui::style::{Color, Modifier, Style};

pub fn state_tone(state: &str) -> Tone {
    if state == "Running" {
        Tone::Success
    } else if state == "Unresponsive" || state.starts_with("Exited") || state.starts_with("Failed")
    {
        Tone::Danger
    } else if state == "Starting" || state == "Stopping" {
        Tone::Warning
    } else {
        Tone::Neutral
    }
}

pub fn state_color(state: &str) -> Color {
    state_tone(state).color()
}

/// Tone of an operation message: failures danger, in-progress warning, finished success, else info.
pub fn outcome_tone(message: &str) -> Tone {
    let lower = message.to_lowercase();
    let any = |words: &[&str]| words.iter().any(|w| lower.contains(w));
    if any(&[
        "fail",
        "error",
        "cannot",
        "unable",
        "unavailable",
        "失败",
        "错误",
        "無法",
        "无法",
        "不可用",
        "失敗",
        "錯誤",
    ]) {
        Tone::Danger
    } else if any(&["…", "...", "running", "waiting", "正在", "等待"]) {
        Tone::Warning
    } else if any(&[
        "completed",
        "saved",
        "applied",
        "started",
        "stopped",
        "updated",
        "imported",
        "完成",
        "成功",
        "已保存",
        "已应用",
        "已啟動",
        "已启动",
        "已停止",
        "已更新",
        "已導入",
        "已导入",
        "已儲存",
        "已套用",
    ]) {
        Tone::Success
    } else {
        Tone::Info
    }
}

/// Color of an operation message, derived from `outcome_tone`.
#[allow(dead_code)]
pub fn outcome_color(message: &str) -> Color {
    outcome_tone(message).color()
}
/// Where a connection leaves: direct, rejected or through a proxy node/group.
pub fn exit_color(outbound: &str) -> Color {
    match outbound {
        "DIRECT" => Color::Green,
        "REJECT" => Color::Red,
        _ => BLUE,
    }
}
pub fn network_color(network: &str) -> Color {
    if network.eq_ignore_ascii_case("udp") {
        Color::Magenta
    } else {
        Color::Cyan
    }
}
/// Newly observed connections use teal while retaining route and status colors.
pub fn connection_row_style(selected: bool, fresh: bool) -> Style {
    match (selected, fresh) {
        (false, false) => Style::default(),
        (true, false) => selected_keep_colors(),
        (false, true) => Style::default().bg(FRESH_BG),
        (true, true) => Style::default()
            .bg(FRESH_SELECTED_BG)
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
    }
}
/// Byte counters: idle flows fade, heavy ones stand out.
pub fn volume_style(bytes: u64) -> Style {
    if bytes < 1024 {
        Style::default().fg(MUTED)
    } else if bytes >= 1024 * 1024 {
        Style::default().add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    }
}
#[cfg(test)]
#[path = "test/theme_test.rs"]
mod tests;
