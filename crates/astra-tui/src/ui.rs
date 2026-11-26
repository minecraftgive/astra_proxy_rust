mod background;
mod chain;
mod commands;
mod connections;
mod dashboard;
mod dns;
mod dns_query;
mod drafts;
mod event_loop;
mod focus;
mod live;
mod monitor;
mod node_transfer;
mod operations;
mod pages;
mod server;
mod settings;
pub(crate) fn preferred_terminal(home: &std::path::Path) -> String {
    settings::load(&home.join(settings::FILE), &Session::default())
        .0
        .terminal
}
mod shell;
mod startup;
pub(crate) use startup::{log_startup, run_silent};
#[cfg(test)]
#[path = "test/ui_stack_test.rs"]
mod stack_tests;
mod terminal_export;
#[cfg(test)]
#[path = "test/ui_test_rpc_test.rs"]
mod test_rpc;
use crate::editor::Editor;
use crate::kit::{TerminalOptions, TerminalSession};
use crate::logs;
use crate::protocol::*;
use crate::{i18n::t, tr};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
#[cfg(test)]
use ratatui::Terminal;
use ratatui::{
    layout::{Constraint, Direction, Layout},
    style::{Color, Style},
    text::{Line, Span, Text},
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap},
    Frame,
};
#[cfg(test)]
use serde::Deserialize;
use shell::{LOGS, PROFILES};
use std::{
    cell::Cell,
    collections::HashMap,
    path::PathBuf,
    time::{Duration, Instant},
};

use crate::client::{preferences::MotionMode, state::*};

#[derive(Clone, Copy)]
struct Palette {
    accent: Option<Color>,
    no_color: bool,
    color_count: u16,
}

fn detect_colors() -> Option<u16> {
    if cfg!(test) {
        Some(u16::MAX)
    } else {
        std::env::var_os("NO_COLOR")
            .is_none()
            .then(crossterm::style::available_color_count)
    }
}

fn terminal_color(color: Color, count: u16) -> Color {
    let Color::Rgb(r, g, b) = color else {
        return color;
    };
    let dist = |c: (u8, u8, u8)| {
        (r as i32 - c.0 as i32).pow(2)
            + (g as i32 - c.1 as i32).pow(2)
            + (b as i32 - c.2 as i32).pow(2)
    };
    if count < 256 {
        const ANSI: [(Color, (u8, u8, u8)); 8] = [
            (Color::Black, (0, 0, 0)),
            (Color::Red, (205, 0, 0)),
            (Color::Green, (0, 205, 0)),
            (Color::Yellow, (205, 205, 0)),
            (Color::Blue, (0, 0, 238)),
            (Color::Magenta, (205, 0, 205)),
            (Color::Cyan, (0, 205, 205)),
            (Color::Gray, (229, 229, 229)),
        ];
        return ANSI.iter().min_by_key(|(_, c)| dist(*c)).unwrap().0;
    }
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let near = |v: u8| {
        (0..6)
            .min_by_key(|&i| (v as i32 - LEVELS[i] as i32).abs())
            .unwrap()
    };
    let (ri, gi, bi) = (near(r), near(g), near(b));
    let gray = (((r as i32 + g as i32 + b as i32) / 3 - 8 + 5) / 10).clamp(0, 23) as u8;
    let lv = 8 + gray * 10;
    if dist((lv, lv, lv)) < dist((LEVELS[ri], LEVELS[gi], LEVELS[bi])) {
        Color::Indexed(232 + gray)
    } else {
        Color::Indexed((16 + 36 * ri + 6 * gi + bi) as u8)
    }
}

struct Ui {
    client: Client,
    scroll: u16,
    help_scroll: Option<u16>,
    synced_help_open: bool,
    synced_scroll_reset_epoch: u64,
    focus: focus::Focus,
    motion: Cell<MotionMode>,
    frame_epoch: Instant,
    frame_interval: Duration,
    detected_colors: Option<u16>,
    theme_palette: Cell<Palette>,
    live_view: live::Viewports,
    dns_viewport: std::cell::Cell<usize>,
    dns_detail_max: std::cell::Cell<u16>,
    dns_query_max: std::cell::Cell<u16>,
    dns_status_max: std::cell::Cell<u16>,
    palette: Option<shell::Palette>,
    /// Reject late view-opening results after the user has switched overlays.
    profile_viewport: std::cell::Cell<usize>,
    /// Items reachable by Overview scrolling; narrow layouts include proxy groups.
    overview_cursor: usize,
    chain_focus: std::cell::RefCell<Option<(String, u32, chain::Source)>>,
    overview_item_count: std::cell::Cell<usize>,
    /// Proxy group unfolded in place in the Overview's group column, and the
    /// node row under the cursor inside it (None while the group row is focused).
    overview_unfolded: Option<String>,
    overview_member: Option<usize>,
    /// First time each transient notice was shown; errors remain until resolved.
    /// Next expiry from the last rendered notices, consumed once to wake an idle UI.
    hits: std::cell::RefCell<crate::kit::HitMap<dashboard::Target>>,
    menu: Option<usize>,
    /// The pending Diagnostics action was requested as network tools.
    vim_g: bool,
    operation_steps: Vec<String>,
    operation_result: Option<String>,
    task_view: background::TaskView,
    monitor_max_scroll: std::cell::Cell<u16>,
    /// Open the editor's search as soon as a requested editor arrives.
    settings_cursor: usize,
    settings_view: settings::View,
    /// Mouse capture change for the event loop, which owns the terminal.
    mouse_request: Option<bool>,
}
impl std::ops::Deref for Ui {
    type Target = Client;
    fn deref(&self) -> &Client {
        &self.client
    }
}
impl std::ops::DerefMut for Ui {
    fn deref_mut(&mut self) -> &mut Client {
        &mut self.client
    }
}

impl Ui {
    fn sync_overlays(&mut self) {
        if self.client.overlays.scroll_reset_epoch != self.synced_scroll_reset_epoch {
            self.scroll = 0;
            self.synced_scroll_reset_epoch = self.client.overlays.scroll_reset_epoch;
        }
        if self.client.overlays.help_open != self.synced_help_open {
            self.synced_help_open = self.client.overlays.help_open;
            self.help_scroll = self.synced_help_open.then_some(0);
        } else if self.help_scroll.is_some() != self.synced_help_open {
            self.synced_help_open = self.help_scroll.is_some();
            self.client.overlays.help_open = self.synced_help_open;
        }
    }

    fn set_help_scroll(&mut self, value: Option<u16>) {
        self.help_scroll = value;
        self.synced_help_open = value.is_some();
        self.client.overlays.help_open = self.synced_help_open;
    }

    fn submit_prompt_with_recovery(&mut self, input: String) -> Input {
        let out = match self.client.submit_prompt(input) {
            Ok(input) => input,
            Err(error) => {
                self.prompt = None;
                self.fail(
                    format!("{:#}", error.error),
                    Resume::Prompt(error.prompt, error.input),
                );
                Input::Idle
            }
        };
        self.sync_overlays();
        out
    }

    fn recover_key(&mut self, key: KeyCode) -> Input {
        use crate::client::prompts::RecoveryAction;
        let out = match key {
            KeyCode::Esc | KeyCode::Char('b') => self.client.recover(RecoveryAction::Back),
            KeyCode::Char('c') => self.client.recover(RecoveryAction::Continue),
            KeyCode::Up => {
                self.scroll = self.scroll.saturating_sub(1);
                Input::Idle
            }
            KeyCode::Down => {
                self.scroll = self.scroll.saturating_add(1);
                Input::Idle
            }
            _ => Input::Idle,
        };
        self.sync_overlays();
        out
    }

    fn new(session: Session) -> Self {
        let remote =
            std::env::var_os("SSH_CONNECTION").is_some() || std::env::var_os("SSH_TTY").is_some();
        let detected_colors = detect_colors();
        let theme_palette = Palette {
            accent: None,
            no_color: detected_colors.is_none(),
            color_count: detected_colors.unwrap_or(u16::MAX),
        };
        let motion = Cell::new(session.motion);
        let client = Client::from_session(session);
        let help_scroll = client.overlays.help_open.then_some(0);
        let synced_help_open = client.overlays.help_open;
        let synced_scroll_reset_epoch = client.overlays.scroll_reset_epoch;
        Self {
            client,
            scroll: 0,
            help_scroll,
            synced_help_open,
            synced_scroll_reset_epoch,
            focus: Default::default(),
            motion,
            frame_epoch: Instant::now(),
            frame_interval: Duration::from_millis(if remote { 67 } else { 34 }),
            detected_colors,
            theme_palette: Cell::new(theme_palette),
            live_view: Default::default(),
            dns_viewport: Default::default(),
            dns_detail_max: Default::default(),
            dns_query_max: Default::default(),
            dns_status_max: Default::default(),
            palette: None,
            profile_viewport: std::cell::Cell::new(1),
            overview_cursor: 0,
            chain_focus: Default::default(),
            overview_item_count: Default::default(),
            overview_unfolded: None,
            overview_member: None,
            hits: Default::default(),
            menu: None,
            vim_g: false,
            operation_steps: Vec::new(),
            operation_result: None,
            task_view: Default::default(),
            monitor_max_scroll: Default::default(),
            settings_cursor: 0,
            settings_view: Default::default(),
            mouse_request: None,
        }
    }
    pub(super) fn motion_mode(&self) -> MotionMode {
        self.motion.get()
    }
    pub(super) fn spinner(&self) -> &'static str {
        const FRAMES: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];
        if self.motion.get() != MotionMode::Normal {
            return "⟳";
        }
        let step = (self.frame_epoch.elapsed().as_millis() / 80) as usize;
        FRAMES[step % FRAMES.len()]
    }
    pub(super) fn set_palette(&self, accent: Color, depth: settings::ColorDepth) {
        let (no_color, color_count) = match depth {
            settings::ColorDepth::Auto => (
                self.detected_colors.is_none(),
                self.detected_colors.unwrap_or(u16::MAX),
            ),
            settings::ColorDepth::TrueColor => (false, u16::MAX),
            settings::ColorDepth::Ansi256 => (false, 256),
            settings::ColorDepth::Ansi16 => (false, 16),
            settings::ColorDepth::Monochrome => (true, 0),
        };
        self.theme_palette.set(Palette {
            accent: (accent != crate::theme::BLUE).then_some(accent),
            no_color,
            color_count,
        });
    }
    fn apply_palette(&self, f: &mut Frame<'_>) {
        let palette = self.theme_palette.get();
        let downsample = palette.no_color || palette.color_count < u16::MAX;
        if palette.accent.is_none() && !downsample {
            return;
        }
        let map = |c: Color| -> Color {
            let c = match palette.accent {
                Some(accent) if c == crate::theme::BLUE => accent,
                _ => c,
            };
            if palette.no_color {
                Color::Reset
            } else if palette.color_count < u16::MAX {
                terminal_color(c, palette.color_count)
            } else {
                c
            }
        };
        for cell in &mut f.buffer_mut().content {
            cell.fg = map(cell.fg);
            cell.bg = map(cell.bg);
        }
    }
    /// Switches the Profiles list between proxy instances and rule cores.
    fn paste(&mut self, text: &str) {
        self.sync_overlays();
        if self.overlays.monitor.is_some() {
            return;
        }
        if self.background_paste(text) {
            return;
        }
        if self.help_scroll.is_some() {
            return;
        }
        if let Some(palette) = &mut self.palette {
            palette.insert(text);
            return;
        }
        if self.recovery.is_some()
            || self.menu.is_some()
            || self.overlays.diagnostics.is_some()
            || self.overlays.explanation.is_some()
            || self.prompt.as_ref().is_some_and(Prompt::confirmation)
        {
            return;
        }
        if self.page == shell::DNS && self.dns_state.query_open {
            if self.dns_state.query_field == 0 {
                let room = 253usize.saturating_sub(self.dns_state.target.len());
                self.dns_state.target.extend(
                    text.chars()
                        .filter(|c| c.is_ascii() && !c.is_control())
                        .take(room),
                );
            }
        } else if self.page == shell::DNS && self.dns_state.filtering {
            self.dns_state
                .filter
                .extend(text.chars().filter(|c| !c.is_control()));
            self.dns_state.selected = None;
        } else {
            self.client.paste_content(text);
        }
        self.sync_overlays();
    }
    fn key(&mut self, mut key: event::KeyEvent) -> Input {
        self.sync_overlays();
        if key.kind == KeyEventKind::Release {
            return Input::Idle;
        }
        if key.kind == KeyEventKind::Repeat {
            let navigation = matches!(
                key.code,
                KeyCode::Up
                    | KeyCode::Down
                    | KeyCode::Left
                    | KeyCode::Right
                    | KeyCode::Home
                    | KeyCode::End
                    | KeyCode::PageUp
                    | KeyCode::PageDown
            );
            let text = self.repeat_text_input_active()
                && matches!(
                    key.code,
                    KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Delete
                )
                && !key.modifiers.contains(KeyModifiers::CONTROL);
            if !navigation && !text && !commands::repeatable(key) {
                return Input::Idle;
            }
        }
        if self.keymap_notice_pending
            && matches!(key.code, KeyCode::Enter | KeyCode::Esc | KeyCode::F(1))
        {
            self.keymap_notice_pending = false;
            self.overlays.help_override = None;
            self.set_help_scroll(if key.code == KeyCode::F(1) {
                Some(0)
            } else {
                None
            });
            return Input::Idle;
        }
        // NetTool owns its page shortcuts before global navigation. Overlays
        // above it retain their own input and application commands.
        if !self.keymap_notice_pending
            && self.palette.is_none()
            && self.help_scroll.is_none()
            && self.overlays.monitor.is_none()
            && !self.client.tasks.showing_details()
            && self.tui_viewer.is_none()
            && self.overlays.explanation.is_none()
            && self.recovery.is_none()
            && self.prompt.is_none()
            && self.menu.is_none()
        {
            if let Some(tools) = self
                .overlays
                .diagnostics
                .as_mut()
                .and_then(|view| view.tools.as_mut())
            {
                if matches!(key.code, KeyCode::F(1..=12)) {
                    return Input::Idle;
                }
                if key.modifiers == KeyModifiers::CONTROL
                    && matches!(
                        key.code,
                        KeyCode::Char('d' | 'p' | 'r' | 'o' | 'y' | 'e' | 'l')
                            | KeyCode::Up
                            | KeyCode::Down
                            | KeyCode::Left
                            | KeyCode::Right
                    )
                {
                    tools.key(key);
                    return Input::Idle;
                }
            }
        }
        // Do not reinterpret Alt/Super/Hyper/Meta chords as unmodified page actions or text.
        if key.modifiers.intersects(
            KeyModifiers::ALT | KeyModifiers::SUPER | KeyModifiers::HYPER | KeyModifiers::META,
        ) {
            return Input::Idle;
        }
        if let Some(input) = self.command_key(key) {
            self.sync_overlays();
            return input;
        }
        let max_scroll = self.monitor_max_scroll.get();
        if let Some(view) = &mut self.overlays.monitor {
            if key.code == KeyCode::Esc {
                self.overlays.monitor = None;
            } else {
                view.max_scroll = max_scroll;
                view.key(key);
            }
            return Input::Idle;
        }
        if self.client.tasks.showing_details() || self.tui_viewer.is_some() {
            if let Some(input) = self.background_key(key) {
                self.sync_overlays();
                return input;
            }
        }
        // Editable palette text must never pass through underlying editor aliases.
        if self.palette.is_some() {
            let out = self.palette_key(key);
            self.sync_overlays();
            return out;
        }
        if self.page == shell::SETTINGS && self.terminals.picker.is_some() && self.live_input() {
            if let Some(input) = self.settings_key(key) {
                self.sync_overlays();
                return input;
            }
        }
        if self.page == shell::DNS
            && self.live_input()
            && (self.dns_state.filtering || self.dns_state.query_open)
        {
            let out = self.dns_key(key).unwrap_or(Input::Idle);
            self.sync_overlays();
            return out;
        }
        if let Some(input) = self.focus_key(key) {
            self.sync_overlays();
            return input;
        }
        if !self.text_input_active()
            && !self.vim_keys
            && matches!(key.code, KeyCode::Char('h' | 'j' | 'k' | 'l' | 'g' | 'G'))
        {
            return Input::Idle;
        }
        if self.active_editor().is_some_and(Editor::browsing)
            || (self.page == PROFILES && self.prompt.is_none() && self.menu.is_none())
        {
            if key.code == KeyCode::Insert {
                key.code = KeyCode::Char('n');
            }
            if key.code == KeyCode::Delete {
                key.code = KeyCode::Char('d');
            }
        }
        if let Some(input) = self.background_key(key) {
            self.sync_overlays();
            return input;
        }
        if self.page == shell::DNS && self.live_input() {
            if let Some(input) = self.dns_key(key) {
                self.sync_overlays();
                return input;
            }
        }
        // Dialogs and local input modes consume Escape before page history.
        if key.code == KeyCode::Esc
            && self.can_switch_page()
            && !self.live_state.connection_filtering
            && self.runtime_picker.is_none()
            && self.terminals.picker.is_none()
            && !self.live_detail_open()
            && self.active_editor().is_none()
            && !(self.page == shell::CONNECTIONS && !self.live_state.connection_filter.is_empty())
        {
            let out = self.navigate_back();
            self.sync_overlays();
            return out;
        }
        if let Some(input) = self.viewer_page_key(key) {
            self.sync_overlays();
            return input;
        }
        if self.page == shell::SETTINGS && self.live_input() {
            if let Some(input) = self.settings_key(key) {
                self.sync_overlays();
                return input;
            }
        }
        if self.live_input() {
            if let Some(input) = self.live_key(key) {
                self.sync_overlays();
                return input;
            }
        }
        if self.overview_input() {
            if let Some(input) = self.page_key(key) {
                self.sync_overlays();
                return input;
            }
        }
        let out = self.key_context(key);
        self.sync_overlays();
        out
    }

    fn key_context(&mut self, key: event::KeyEvent) -> Input {
        if self.help_scroll.is_some()
            && key.modifiers == KeyModifiers::CONTROL
            && key.code == KeyCode::Char('c')
        {
            return Input::Quit;
        }
        if let Some(scroll) = &mut self.help_scroll {
            match key.code {
                KeyCode::Esc | KeyCode::Char('?') => self.set_help_scroll(None),
                KeyCode::Down | KeyCode::Char('j') => *scroll = scroll.saturating_add(1),
                KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
                KeyCode::PageDown => *scroll = scroll.saturating_add(10),
                KeyCode::PageUp => *scroll = scroll.saturating_sub(10),
                KeyCode::Home | KeyCode::Char('g') => *scroll = 0,
                _ => {}
            }
            return Input::Idle;
        }
        if key.code == KeyCode::Char('?')
            && self.prompt.is_none()
            && self.recovery.is_none()
            && self.active_editor().is_none_or(Editor::browsing)
            && self.viewer.as_ref().is_none_or(logs::Viewer::browsing)
        {
            self.set_help_scroll(Some(0));
            return Input::Idle;
        }
        if self.recovery.is_some() && !key.modifiers.contains(KeyModifiers::CONTROL) {
            return self.recover_key(key.code);
        }
        if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('c') {
            // Detach with the draft intact; the next launch restores this exact step.
            return Input::Quit;
        }
        if self.recovery.is_some() {
            return Input::Idle;
        }
        if let Some(view) = &mut self.overlays.explanation {
            match key.code {
                KeyCode::Esc => self.overlays.explanation = None,
                KeyCode::Down | KeyCode::Char('j') => view.scroll = view.scroll.saturating_add(1),
                KeyCode::Up | KeyCode::Char('k') => view.scroll = view.scroll.saturating_sub(1),
                KeyCode::PageDown => view.scroll = view.scroll.saturating_add(10),
                KeyCode::PageUp => view.scroll = view.scroll.saturating_sub(10),
                _ => {}
            }
            return Input::Idle;
        }
        if let Some(view) = &mut self.overlays.diagnostics {
            if key.code == KeyCode::Esc && !view.handles_escape() {
                self.overlays.diagnostics = None;
            } else {
                view.key(key);
                if view.closed() {
                    self.overlays.diagnostics = None;
                }
            }
            return Input::Idle;
        }
        if self.menu.is_some() {
            return self.key_operations_menu(key);
        }
        if let Some(input) = self.key_node_transfer(key) {
            return input;
        }
        if self.prompt.as_ref().is_some_and(Prompt::confirmation) {
            return self.key_confirm_prompt(key);
        }
        if self.prompt.is_some() {
            return self.key_text_prompt(key);
        } else if key.code == KeyCode::Char('t')
            && key.modifiers.contains(KeyModifiers::CONTROL)
            && self.kind == Kind::Core
            && self.active_editor().is_some_and(Editor::browsing)
        {
            if let Some(editor) = &self.editor {
                let name = editor.name.clone();
                self.prompt(Prompt::Explain(name));
            } else {
                return self.explain_active_route();
            }
        } else if self.active_editor().is_some() {
            return self.key_editor_focus(key);
        } else if self.viewer.is_some() {
            return self.key_log_focus(key);
        } else if self.page == PROFILES {
            return self.key_profiles_focus(key);
        }
        Input::Idle
    }

    fn key_operations_menu(&mut self, key: event::KeyEvent) -> Input {
        if let Some(selected) = self.menu {
            let operations = self.operations();
            match key.code {
                KeyCode::Esc | KeyCode::Left | KeyCode::Char('h') => self.menu = None,
                KeyCode::Up | KeyCode::Char('k') => self.menu = Some(selected.saturating_sub(1)),
                KeyCode::Down | KeyCode::Char('j') => {
                    self.menu = Some((selected + 1).min(operations.len().saturating_sub(1)))
                }
                KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                    self.menu = None;
                    if let Some(operation) = operations.get(selected) {
                        return self.operation(*operation);
                    }
                }
                _ => {}
            }
            return Input::Idle;
        }
        Input::Idle
    }

    fn key_confirm_prompt(&mut self, key: event::KeyEvent) -> Input {
        if self.prompt.as_ref().is_some_and(Prompt::confirmation) {
            match key.code {
                KeyCode::Esc => self.prompt = None,
                KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => {
                    self.overlays.confirmation_accept = !self.overlays.confirmation_accept
                }
                KeyCode::Enter if !self.overlays.confirmation_accept => self.prompt = None,
                KeyCode::Enter => {
                    return self.submit_prompt_with_recovery("yes".into());
                }
                KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
                KeyCode::Down => self.scroll = self.scroll.saturating_add(1),
                _ => {}
            }
            return Input::Idle;
        }
        Input::Idle
    }

    fn key_text_prompt(&mut self, key: event::KeyEvent) -> Input {
        match key.code {
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.input.clear();
                self.input_cursor = 0;
                self.overlays.prefilled_input = false;
            }
            KeyCode::Esc => self.client.cancel_prompt(),
            KeyCode::Left => {
                self.overlays.prefilled_input = false;
                self.input_cursor = self.input_cursor.saturating_sub(1);
            }
            KeyCode::Right => {
                self.overlays.prefilled_input = false;
                self.input_cursor = (self.input_cursor + 1).min(self.input.chars().count());
            }
            KeyCode::Home => {
                self.overlays.prefilled_input = false;
                self.input_cursor = 0;
            }
            KeyCode::End => {
                self.overlays.prefilled_input = false;
                self.input_cursor = self.input.chars().count();
            }
            KeyCode::Backspace | KeyCode::Delete if self.overlays.prefilled_input => {
                self.input.clear();
                self.input_cursor = 0;
                self.overlays.prefilled_input = false;
            }
            KeyCode::Backspace if self.input_cursor > 0 => {
                self.input_cursor -= 1;
                let byte = self.prompt_byte();
                self.input.remove(byte);
            }
            KeyCode::Delete if self.input_cursor < self.input.chars().count() => {
                let byte = self.prompt_byte();
                self.input.remove(byte);
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                if self.overlays.prefilled_input {
                    self.input.clear();
                    self.input_cursor = 0;
                    self.overlays.prefilled_input = false;
                }
                let byte = self.prompt_byte();
                self.input.insert(byte, c);
                self.input_cursor += 1;
            }
            KeyCode::Enter => {
                return self.submit_prompt_with_recovery(self.input.clone());
            }
            _ => {}
        }
        Input::Idle
    }

    fn key_editor_focus(&mut self, key: event::KeyEvent) -> Input {
        use crate::client::intents::EditorAction;
        let routing = self.editor.is_none() && self.editing_routing();
        let Some(editor) = self.active_editor() else {
            return Input::Idle;
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let no_ctrl_alt = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if routing && editor.browsing() && no_ctrl_alt {
            match key.code {
                KeyCode::Char('t') => return self.explain_active_route(),
                KeyCode::Char('c') if !editor.form.vim_z => return self.toggle_active(),
                KeyCode::Char('U') => {
                    return self.active_operation(Operation::UpdateSubscriptions);
                }
                _ => {}
            }
        }
        let action = if !routing && editor.requests_subscription_update(key) {
            Some(EditorAction::UpdateSubscriptions)
        } else if ctrl && key.code == KeyCode::Char('o') {
            Some(EditorAction::Import)
        } else if ctrl && matches!(key.code, KeyCode::Char('i' | 'I')) && editor.browsing() {
            Some(EditorAction::ImportItems {
                rules: routing
                    || key.code == KeyCode::Char('I')
                    || key.modifiers.contains(KeyModifiers::SHIFT),
            })
        } else if ctrl && matches!(key.code, KeyCode::Char('e' | 'E')) && editor.browsing() {
            Some(EditorAction::ExportItems {
                share: !routing
                    && (key.code == KeyCode::Char('E')
                        || key.modifiers.contains(KeyModifiers::SHIFT)),
            })
        } else if ctrl && key.code == KeyCode::Char('s') {
            Some(EditorAction::Save)
        } else if ctrl && key.code == KeyCode::Char('f') && editor.browsing() {
            Some(EditorAction::Search)
        } else if !routing && key.code == KeyCode::Esc && editor.can_close() {
            Some(EditorAction::Suspend)
        } else {
            None
        };
        if let Some(action) = action {
            return self.client.editor_action(action);
        }
        if let Some(editor) = self.active_editor_mut() {
            if let Err(error) = editor.key(key) {
                self.fail(format!("{error:#}"), Resume::Editor);
            }
        }
        Input::Idle
    }

    fn key_log_focus(&mut self, key: event::KeyEvent) -> Input {
        let command = self.viewer.as_mut().unwrap().key(key);
        self.client.log_command(command)
    }

    fn key_profiles_focus(&mut self, key: event::KeyEvent) -> Input {
        let index = self.index();
        let name = self.selected().map(|r| r.instance.name.clone());
        if key.code == KeyCode::Char('g') && key.modifiers.is_empty() {
            if self.vim_g {
                self.selections[index] = 0;
                self.vim_g = false;
            } else {
                self.vim_g = true;
            }
            return Input::Idle;
        }
        self.vim_g = false;
        match key.code {
            KeyCode::Char('q') => return Input::Quit,
            KeyCode::Tab => {
                let kind = next_kind(self.kind);
                self.client.switch_core(kind);
            }
            KeyCode::Left | KeyCode::Char('h') => self.switch_core(Kind::Core),
            KeyCode::Right | KeyCode::Char('l') => self.switch_core(Kind::Server),
            KeyCode::Up | KeyCode::Char('k') => {
                self.selections[index] = self.selections[index].saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.selections[index] =
                    (self.selections[index] + 1).min(self.rows().len().saturating_sub(1))
            }
            KeyCode::Home => self.selections[index] = 0,
            KeyCode::End | KeyCode::Char('G') => {
                self.selections[index] = self.rows().len().saturating_sub(1)
            }
            KeyCode::PageDown => {
                self.selections[index] = (self.selections[index]
                    + self.profile_viewport.get().max(1))
                .min(self.rows().len().saturating_sub(1))
            }
            KeyCode::PageUp => {
                self.selections[index] =
                    self.selections[index].saturating_sub(self.profile_viewport.get().max(1))
            }
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.selections[index] = (self.selections[index]
                    + self.profile_viewport.get().max(1))
                .min(self.rows().len().saturating_sub(1))
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.selections[index] =
                    self.selections[index].saturating_sub(self.profile_viewport.get().max(1))
            }
            KeyCode::Char('n') => {
                return self
                    .client
                    .profile_action(crate::client::intents::ProfileAction::Create)
            }
            KeyCode::Enter if name.is_some() => self.menu = Some(0),
            KeyCode::Char(c)
                if name.is_some()
                    && !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                // Activation is explicit; Space is reserved for local selection/pause.
                let operation = match c {
                    'c' => {
                        return self
                            .client
                            .profile_action(crate::client::intents::ProfileAction::Toggle)
                    }
                    's' => Operation::Start,
                    'x' => Operation::Stop,
                    'r' => Operation::Reload,
                    'e' => Operation::Edit,
                    'L' => Operation::Logs,
                    't' => {
                        return self
                            .client
                            .profile_action(crate::client::intents::ProfileAction::Inspect)
                    }
                    'd' => Operation::Remove,
                    'y' => Operation::Copy,
                    'E' => Operation::ExportConfig,
                    'P' => Operation::ExportTerminal,
                    'v' => {
                        return self
                            .client
                            .profile_action(crate::client::intents::ProfileAction::Validate)
                    }
                    _ => return Input::Idle,
                };
                return self.operation(operation);
            }
            _ => {}
        }
        Input::Idle
    }

    fn operation_text(&self) -> String {
        if self.operation_steps.is_empty()
            || self
                .operation_result
                .as_ref()
                .is_some_and(|result| result != &self.message)
        {
            return t(&self.message).to_owned();
        }
        self.operation_steps.last().cloned().unwrap_or_default()
    }
    #[cfg(test)]
    async fn execute(
        &mut self,
        socket: &std::path::Path,
        action: Action,
        origin: Option<(Prompt, String)>,
    ) -> bool {
        let input = operations::OperationInput::capture(self);
        let result = operations::perform(socket, input, action.clone(), origin).await;
        self.apply_operation(
            result,
            &action,
            operations::ApplyContext {
                same: true,
                log_target_current: true,
                background: false,
            },
        )
    }
    fn draw(&self, terminal: &mut crate::kit::Screen) -> Result<()> {
        crate::kit::frame::draw(terminal, |frame| {
            self.render(frame);
            self.apply_palette(frame);
        })?;
        Ok(())
    }
    /// Details of the selected instance: labels muted, state in its status color.
    fn selection_status(&self) -> Text<'static> {
        let Some(row) = self.selected() else {
            return Text::default();
        };
        let muted = Style::default().fg(dashboard::MUTED);
        let mut text = Text::from(vec![
            Line::styled(row.instance.config.display().to_string(), muted),
            Line::from(vec![
                Span::styled(format!("{}: ", t("State")), muted),
                Span::styled(
                    t(&row.state).to_owned(),
                    Style::default().fg(crate::theme::state_color(&row.state)),
                ),
            ]),
            Line::from(vec![
                Span::styled("PID ", muted),
                Span::raw(
                    row.pid
                        .map(|pid| pid.to_string())
                        .unwrap_or_else(|| "—".into()),
                ),
                Span::styled(format!(" · {} ", t("Uptime")), muted),
                Span::raw(uptime(row.uptime)),
            ]),
        ]);
        let mut lines: Vec<String> = Vec::new();
        if let Some(details) = self.details.get(&row.instance.name) {
            if !details.modes.is_empty() {
                lines.push(
                    details
                        .modes
                        .iter()
                        .map(|mode| t(mode))
                        .collect::<Vec<_>>()
                        .join(" + "),
                );
            }
            lines.extend(details.listeners.iter().cloned());
            lines.push(format!(
                "{}: {}",
                t("Log level"),
                details.log_level.as_str().to_uppercase()
            ));
            lines.push(tr!(
                "{} outbounds: {}",
                details.outbound_count,
                details.outbounds.join(", ")
            ));
            if row.instance.kind == Kind::Core && !details.modes.iter().any(|m| m == "Standalone") {
                lines.push(tr!("{} rules", details.rules));
            }
        }
        text.extend(lines.into_iter().map(Line::from));
        text
    }
    fn render(&self, f: &mut Frame<'_>) {
        self.hits.borrow_mut().clear();
        if let Some(view) = &self.overlays.monitor {
            self.monitor_max_scroll
                .set(monitor::render(view, f, f.area()));
            return;
        }
        if let Some(view) = &self.overlays.diagnostics {
            crate::diagnostics::render(view, f, f.area());
            self.render_palette(f);
            if let Some(scroll) = self.help_scroll {
                let text = self.command_help();
                let area = f.area();
                crate::help::render(
                    f,
                    area,
                    &text,
                    scroll,
                    Block::default().borders(Borders::ALL).title(t("Help")),
                    self.overlays.help_override.is_none(),
                );
            }
            self.render_background(f);
            return;
        }
        let content_area = self.render_frame(f);
        let list_page = self.page == PROFILES
            && self.editor.is_none()
            && self.viewer.is_none()
            && self.recovery.is_none();
        let detail_height = if self.prompt.is_some() {
            3
        } else if list_page {
            (Paragraph::new(self.selection_status())
                .wrap(Wrap { trim: false })
                .line_count(content_area.width.max(1)) as u16)
                .min((content_area.height / 2).max(1))
        } else {
            0
        };
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(3), Constraint::Length(detail_height)])
            .split(content_area);
        self.render_content(f, chunks[0]);
        self.render_detail(f, chunks[1], list_page);
        self.render_import_confirmation(f);
        self.render_force_start_confirmation(f);
        self.render_node_transfer(f);
        if let Some(view) = &self.overlays.diagnostics {
            crate::diagnostics::render(view, f, f.area());
        }
        if let Some(view) = &self.overlays.explanation {
            crate::explanation::render(view, f, f.area());
        }
        self.render_selection_menu(f);
        self.render_palette(f);
        self.render_page_help(f);
        self.render_background(f);
    }

    fn render_content(&self, f: &mut Frame<'_>, area: ratatui::layout::Rect) {
        if let Some(recovery) = &self.recovery {
            f.render_widget(
                Paragraph::new(&*recovery.message)
                    .scroll((self.scroll, 0))
                    .wrap(Wrap { trim: false })
                    .style(Style::default().fg(Color::Yellow))
                    .block(Block::default().title(t("Paused")).borders(Borders::ALL)),
                area,
            );
        } else if let Some(editor) = &self.editor {
            crate::editor::render(editor, f, area);
        } else if self.page == LOGS {
            self.render_logs_page(f, area);
        } else if let Some(viewer) = &self.viewer {
            logs::render(viewer, f, area);
        } else if self.page == shell::SETTINGS {
            self.render_settings(f, area);
        } else if self.kind == Kind::Server && self.page != PROFILES {
            self.render_server(f, area);
        } else {
            match self.page {
                shell::OVERVIEW => self.render_overview(f, area),
                shell::PROXIES => self.render_live_groups(f, area),
                shell::CONNECTIONS => self.render_connections(f, area),
                shell::DNS => self.render_dns(f, area),
                shell::RULES => self.render_rules(f, area),
                _ => self.render_profiles(f, area),
            }
        }
    }

    fn render_detail(&self, f: &mut Frame<'_>, area: ratatui::layout::Rect, list_page: bool) {
        let detail: Text = if let Some(prompt) = &self.prompt {
            if prompt.picker() {
                prompt.title().into()
            } else if prompt.confirmation() {
                format!(
                    "{}\n{}   {} · Tab / ←→ select · Enter apply · Esc cancel",
                    prompt.title(),
                    if self.overlays.confirmation_accept {
                        "  Cancel  "
                    } else {
                        "[ Cancel ]"
                    },
                    if self.overlays.confirmation_accept {
                        "[ Confirm ]"
                    } else {
                        "  Confirm  "
                    }
                )
                .into()
            } else {
                let byte = self.prompt_byte();
                format!(
                    "{}\n> {}▏{}",
                    prompt.title(),
                    &self.input[..byte],
                    &self.input[byte..]
                )
                .into()
            }
        } else if list_page {
            self.selection_status()
        } else {
            Text::default()
        };
        f.render_widget(
            Paragraph::new(detail)
                .wrap(Wrap { trim: false })
                .style(if self.prompt.is_some() {
                    Style::default().fg(Color::Yellow)
                } else {
                    Style::default()
                }),
            area,
        );
    }

    fn render_import_confirmation(&self, f: &mut Frame<'_>) {
        if let Some(Prompt::ImportConfirm { notices, .. }) = &self.prompt {
            let popup = crate::help::popup(f.area(), notices);
            f.render_widget(Clear, popup);
            f.render_widget(
                Paragraph::new(notices.as_str())
                    .wrap(Wrap { trim: false })
                    .scroll((self.scroll, 0))
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .title(t("Replace editor draft?"))
                            .title_bottom(if self.overlays.confirmation_accept {
                                t("Cancel   [Confirm] · Tab select · Enter apply · Esc cancel")
                            } else {
                                t("[Cancel]   Confirm · Tab select · Enter apply · Esc cancel")
                            }),
                    ),
                popup,
            );
        }
    }

    fn render_force_start_confirmation(&self, f: &mut Frame<'_>) {
        if let Some(Prompt::ForceStart(name)) = &self.prompt {
            let text = Prompt::ForceStart(name.clone()).body().unwrap();
            let popup = crate::help::popup(f.area(), &text);
            f.render_widget(Clear, popup);
            f.render_widget(
                Paragraph::new(text)
                    .wrap(Wrap { trim: false })
                    .scroll((self.scroll, 0))
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .title(t("Force start and replace previous sessions?"))
                            .title_bottom(if self.overlays.confirmation_accept {
                                t("Cancel   [Confirm] · Tab select · Enter apply · Esc cancel")
                            } else {
                                t("[Cancel]   Confirm · Tab select · Enter apply · Esc cancel")
                            }),
                    ),
                popup,
            );
        }
    }

    fn render_selection_menu(&self, f: &mut Frame<'_>) {
        if self.menu.is_some() {
            let height = self.operations().len() + 2;
            let area = f.area();
            let width = area.width.saturating_sub(4).min(64);
            let height = (height as u16).min(18).min(area.height.saturating_sub(2));
            let popup = ratatui::layout::Rect::new(
                area.x + area.width.saturating_sub(width) / 2,
                area.y + area.height.saturating_sub(height) / 2,
                width,
                height,
            );
            f.render_widget(Clear, popup);
            self.hits.borrow_mut().clear();
            let (items, selected, title, help): (Vec<ListItem>, usize, String, &str) = (
                self.operations()
                    .iter()
                    .map(|operation| ListItem::new(operation.label()))
                    .collect(),
                self.menu.unwrap_or(0),
                tr!(
                    "Actions · {}",
                    self.selected()
                        .map(|row| row.instance.name.as_str())
                        .unwrap_or_default()
                ),
                t("↑↓ select · Enter apply · Esc back"),
            );
            let mut state = ListState::default().with_selected(Some(selected));
            f.render_stateful_widget(
                List::new(items)
                    .block(
                        Block::default()
                            .title(title)
                            .title_bottom(help)
                            .borders(Borders::ALL),
                    )
                    .highlight_style(crate::theme::selected())
                    .highlight_symbol("› "),
                popup,
                &mut state,
            );
            self.menu_hits(popup, state.offset());
        }
    }

    fn render_page_help(&self, f: &mut Frame<'_>) {
        if let Some(scroll) = self.help_scroll {
            let text = self.command_help();
            let popup = crate::help::popup(f.area(), &text);
            crate::help::render(
                f,
                popup,
                &text,
                scroll,
                Block::default()
                    .title(t("Page operations"))
                    .title_bottom(Line::from(crate::theme::key_hints(t(
                        "↑↓ scroll · ? / Esc close",
                    ))))
                    .borders(Borders::ALL),
                self.overlays.help_override.is_none(),
            );
        }
    }
}

pub use crate::client::operations::action_description;

fn uptime(seconds: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

pub async fn run(
    socket: PathBuf,
    context: crate::windows::Context,
    launch: crate::windows::Launch,
) -> Result<()> {
    tokio::task::LocalSet::new()
        .run_until(event_loop::run_local(socket, context, launch))
        .await
}
/// Ask the manager for a hand-off, run sudo on the real terminal, and wait for
/// the elevated core as a background job so the UI stays responsive.
#[cfg(unix)]
async fn elevate(
    ui: &mut Ui,
    jobs: &mut background::Jobs,
    socket: &std::path::Path,
    name: String,
    expected_pid: Option<u32>,
    terminal: &mut crate::kit::Screen,
    screen: &mut TerminalSession,
) {
    let offer = match prepare_elevation(socket, name.clone(), expected_pid).await {
        Ok(offer) => offer,
        Err(error) => {
            ui.message = format!("{error:#}");
            return;
        }
    };
    // Re-check the paths immediately before launch. Installation trust is
    // advisory for Astra; the system sudo helper must remain root-controlled.
    let (program, sudo) = match astra_platform::unix_handoff::inspect_program(&offer.binary)
        .and_then(|program| {
            astra_platform::unix_handoff::ensure_root_controlled(&offer.sudo)
                .map(|sudo| (program, sudo))
        }) {
        Ok(paths) => paths,
        Err(error) => {
            ui.message = format!("{error:#}");
            return;
        }
    };
    let launched = (|| -> Result<std::process::ExitStatus> {
        screen.suspend()?;
        if let Some(warning) = &program.warning {
            use std::io::Write;
            let _ = writeln!(std::io::stderr().lock(), "WARN: {warning}");
        }
        #[cfg(unix)]
        let _interrupt = astra_platform::client_os::process::IgnoreInterrupt::install();
        std::process::Command::new(&sudo)
            .arg(&program.path)
            .args(["--unix-elevated"])
            .arg(&offer.socket)
            .arg(&offer.ticket)
            .status()
            .map_err(Into::into)
    })();
    // Always restore the TUI, including when sudo or the terminal setup fails.
    let restored = (|| -> Result<()> {
        screen.resume()?;
        terminal.backend_mut().writer_mut().invalidate();
        Ok(())
    })();
    if let Err(error) = restored {
        ui.message = format!("{error:#}");
        return;
    }
    match launched {
        Ok(status) if status.success() => {
            ui.message =
                t("Administrator permission granted; waiting for the elevated core").into();
            jobs.start(
                ui,
                Action::WaitElevation {
                    name,
                    ticket: offer.ticket,
                },
                None,
            );
        }
        Ok(_) => {
            let _ = cancel_elevation(socket, name.clone(), offer.ticket).await;
            ui.message = t("Administrator permission was not granted").into();
        }
        Err(error) => {
            let _ = cancel_elevation(socket, name, offer.ticket).await;
            ui.message = format!("{error:#}");
        }
    }
}

#[cfg(not(unix))]
async fn elevate(
    ui: &mut Ui,
    _jobs: &mut background::Jobs,
    _socket: &std::path::Path,
    _name: String,
    _expected_pid: Option<u32>,
    _terminal: &mut crate::kit::Screen,
    _screen: &mut TerminalSession,
) {
    ui.message = t("TUN elevation is only available on Linux").into();
}

#[cfg(test)]
#[path = "test/ui_test.rs"]
mod tests;
