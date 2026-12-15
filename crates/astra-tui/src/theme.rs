//! Application semantic state mapping; all visual tokens live in `crate::kit::tokens`.
pub use crate::kit::theme::{
    key_hints, key_hints_fit, mark_matches, selected, selected_keep_colors, Tone,
};
use crate::kit::tokens::{self, Role};
use ratatui::style::{Color, Modifier, Style};

#[allow(dead_code)]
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

#[allow(dead_code)]
pub fn state_color(state: &str) -> Color {
    state_tone(state).color()
}

/// Tone of an operation message: failures danger, in-progress warning, finished success, else info.
#[allow(dead_code)]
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

/// Where a connection leaves: direct, rejected or through a proxy node/group.
pub fn exit_role(outbound: &str) -> Role {
    match outbound {
        "DIRECT" => Role::TextMuted,
        "REJECT" => Role::Danger,
        _ => Role::Accent,
    }
}

#[allow(dead_code)]
pub fn exit_color(outbound: &str) -> Color {
    tokens::color(exit_role(outbound))
}

#[allow(dead_code)]
pub fn network_color(network: &str) -> Color {
    if network.eq_ignore_ascii_case("udp") {
        tokens::color(Role::Upload)
    } else {
        tokens::color(Role::Download)
    }
}

#[allow(dead_code)]
pub fn connection_row_style(is_selected: bool, fresh: bool) -> Style {
    match (is_selected, fresh) {
        (false, false) => Style::default(),
        (true, false) => selected_keep_colors(),
        (false, true) => tokens::bg(Role::SelSubtle),
        (true, true) => tokens::bg(Role::SelSubtle)
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
    }
}

#[allow(dead_code)]
pub fn volume_style(bytes: u64) -> Style {
    if bytes < 1024 {
        tokens::fg(Role::TextMuted)
    } else if bytes >= 1024 * 1024 {
        Style::default().add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    }
}

#[cfg(test)]
#[path = "test/theme_test.rs"]
mod tests;
