mod background;
mod chain;
mod commands;
mod confirm;
mod connections;
mod dashboard;
mod dns;
mod dns_query;
mod drafts;
mod event_loop;
mod focus;
mod layers;
mod live;
mod monitor;
mod node_transfer;
mod operations;
mod pages;
mod server;
mod settings;
pub(crate) fn preferred_terminal(home: &std::path::Path) -> String {
    settings::load(&home.join(settings::FILE)).0.terminal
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
    depth: crate::kit::theme::Depth,
}

fn no_color_disabled(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_none_or(|v| v.is_empty())
}

fn depth_from_count(detected: Option<u16>) -> crate::kit::theme::Depth {
    use crate::kit::theme::Depth;
    match detected {
        None | Some(0..=1) => Depth::Monochrome,
        Some(2..=255) => Depth::Ansi16,
        Some(256..=65534) => Depth::Ansi256,
        Some(u16::MAX) => Depth::TrueColor,
    }
}

fn detect_colors() -> Option<u16> {
    if cfg!(test) {
        Some(u16::MAX)
    } else {
        no_color_disabled(std::env::var_os("NO_COLOR").as_deref())
            .then(crossterm::style::available_color_count)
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
    operation_steps: Vec<String>,
    operation_result: Option<String>,
    task_view: background::TaskView,
    monitor_max_scroll: std::cell::Cell<u16>,
    /// Open the editor's search as soon as a requested editor arrives.
    settings_cursor: usize,
    settings_view: settings::View,
    /// Mouse capture change for the event loop, which owns the terminal.
    mouse_request: Option<bool>,
    quit_after_save: bool,
    quit_confirmed: bool,
    vim_g: bool,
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

    fn submit_prompt(&mut self, input: String) -> Input {
        let out = match self.client.submit_prompt(input) {
            Ok(input) => {
                self.prompt_error = None;
                input
            }
            Err(error) => {
                self.prompt_error = Some(format!("{:#}", error.error));
                Input::Idle
            }
        };
        self.sync_overlays();
        out
    }

    fn new(default_kind: Kind) -> Self {
        let remote =
            std::env::var_os("SSH_CONNECTION").is_some() || std::env::var_os("SSH_TTY").is_some();
        let detected_colors = detect_colors();
        let theme_palette = Palette {
            accent: None,
            depth: depth_from_count(detected_colors),
        };
        let client = Client::new(default_kind);
        let motion = Cell::new(client.preferences.motion);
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
            operation_steps: Vec::new(),
            operation_result: None,
            task_view: Default::default(),
            monitor_max_scroll: Default::default(),
            settings_cursor: 0,
            settings_view: Default::default(),
            mouse_request: None,
            quit_after_save: false,
            quit_confirmed: false,
            vim_g: false,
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
        use crate::kit::theme::Depth;
        let depth = match depth {
            settings::ColorDepth::Auto => depth_from_count(self.detected_colors),
            settings::ColorDepth::TrueColor => Depth::TrueColor,
            settings::ColorDepth::Ansi256 => Depth::Ansi256,
            settings::ColorDepth::Ansi16 => Depth::Ansi16,
            settings::ColorDepth::Monochrome => Depth::Monochrome,
        };
        self.theme_palette.set(Palette {
            accent: (accent != crate::theme::BLUE).then_some(accent),
            depth,
        });
    }
    fn apply_palette(&self, f: &mut Frame<'_>) {
        let palette = self.theme_palette.get();
        if palette.accent.is_none() && palette.depth == crate::kit::theme::Depth::TrueColor {
            return;
        }
        for cell in &mut f.buffer_mut().content {
            let (fg, bg, modifier) = crate::kit::theme::degrade(
                cell.fg,
                cell.bg,
                cell.modifier,
                palette.depth,
                palette.accent,
            );
            cell.fg = fg;
            cell.bg = bg;
            cell.modifier = modifier;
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
        if self.overlays.diagnostics.is_some()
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
            self.prompt_error = None;
            self.client.paste_content(text);
        }
        self.sync_overlays();
    }
    fn key(&mut self, key: event::KeyEvent) -> Input {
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
            ) || (key.modifiers.is_empty()
                && matches!(key.code, KeyCode::Char('h' | 'j' | 'k' | 'l'))
                && self.prompt.as_ref().is_none_or(|p| !p.confirmation()))
                || (key.modifiers == KeyModifiers::CONTROL
                    && matches!(key.code, KeyCode::Char('d' | 'u'))
                    && !self.repeat_text_input_active()
                    && self.prompt.is_none());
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
        let allow_alt_newline = key.modifiers == KeyModifiers::ALT
            && key.code == KeyCode::Enter
            && self
                .prompt
                .as_ref()
                .is_some_and(Prompt::allows_multiline_input);
        if !allow_alt_newline
            && key.modifiers.intersects(
                KeyModifiers::ALT | KeyModifiers::SUPER | KeyModifiers::HYPER | KeyModifiers::META,
            )
        {
            return Input::Idle;
        }
        let out = self.key_with_layers(key);
        self.sync_overlays();
        out
    }

    fn insert_prompt_newline(&mut self) {
        if self.overlays.prefilled_input {
            self.input.clear();
            self.input_cursor = 0;
            self.overlays.prefilled_input = false;
        }
        let byte = self.prompt_byte();
        self.input.insert(byte, '\n');
        self.input_cursor += 1;
        self.prompt_error = None;
    }

    pub(super) fn key_text_prompt(&mut self, key: event::KeyEvent) -> Input {
        let multiline = self
            .prompt
            .as_ref()
            .is_some_and(Prompt::allows_multiline_input);
        match key.code {
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.input.clear();
                self.input_cursor = 0;
                self.prompt_error = None;
                self.overlays.prefilled_input = false;
            }
            KeyCode::Char('j')
                if multiline && key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                self.insert_prompt_newline();
            }
            KeyCode::Enter
                if multiline
                    && key
                        .modifiers
                        .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
            {
                self.insert_prompt_newline();
            }
            KeyCode::Esc => {
                self.prompt_error = None;
                self.client.cancel_prompt();
            }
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
                self.prompt_error = None;
                self.overlays.prefilled_input = false;
            }
            KeyCode::Backspace if self.input_cursor > 0 => {
                self.input_cursor -= 1;
                let byte = self.prompt_byte();
                self.input.remove(byte);
                self.prompt_error = None;
            }
            KeyCode::Delete if self.input_cursor < self.input.chars().count() => {
                let byte = self.prompt_byte();
                self.input.remove(byte);
                self.prompt_error = None;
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
                self.prompt_error = None;
            }
            KeyCode::Enter => {
                return self.submit_prompt(self.input.clone());
            }
            _ => {}
        }
        Input::Idle
    }

    pub(super) fn key_editor_focus(&mut self, key: event::KeyEvent) -> Input {
        use crate::client::editor::EditorScope;
        use crate::client::intents::EditorAction;
        let Some(editor) = self.active_editor() else {
            return Input::Idle;
        };
        let scope = editor.scope;
        let routing = scope == EditorScope::Routing;
        let nodes = scope == EditorScope::Nodes;
        let config = scope == EditorScope::Config;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let no_ctrl_alt = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if ctrl
            && key.code == KeyCode::Char('t')
            && self.kind == Kind::Core
            && editor.browsing()
            && !nodes
        {
            if let Some(editor) = &self.editor {
                let name = editor.name.clone();
                self.prompt(Prompt::Explain(name));
                return Input::Idle;
            }
            return self.explain_active_route();
        }
        if editor.browsing() && no_ctrl_alt && key.code == KeyCode::Char('c') && !editor.form.vim_z
        {
            return self.editor_toggle_connect();
        }
        if routing && editor.browsing() && no_ctrl_alt {
            match key.code {
                KeyCode::Char('t') => return self.explain_active_route(),
                KeyCode::Char('U') => {
                    return self.active_operation(Operation::UpdateSubscriptions);
                }
                _ => {}
            }
        }
        let action = if (config || nodes) && editor.requests_subscription_update(key) {
            Some(EditorAction::UpdateSubscriptions)
        } else if config
            && editor.browsing()
            && editor.requests_migrate_subscriptions(key)
        {
            Some(EditorAction::MigrateSubscriptions)
        } else if config
            && editor.browsing()
            && editor.requests_split_inline_nodes(key)
        {
            Some(EditorAction::SplitInlineNodes)
        } else if nodes && editor.browsing() && no_ctrl_alt && key.code == KeyCode::Char('[') {
            Some(EditorAction::PrevNodeSource)
        } else if nodes && editor.browsing() && no_ctrl_alt && key.code == KeyCode::Char(']') {
            Some(EditorAction::NextNodeSource)
        } else if nodes && editor.browsing() && no_ctrl_alt && key.code == KeyCode::Char('A') {
            Some(EditorAction::AttachNodeFile)
        } else if nodes && editor.browsing() && no_ctrl_alt && key.code == KeyCode::Char('S') {
            Some(EditorAction::AddSubscriptionNodeFile)
        } else if nodes && editor.browsing() && no_ctrl_alt && key.code == KeyCode::Char('X') {
            Some(EditorAction::DetachNodeFile)
        } else if ctrl && key.code == KeyCode::Char('o') {
            Some(EditorAction::Import)
        } else if ctrl && matches!(key.code, KeyCode::Char('i' | 'I')) && editor.browsing() {
            Some(EditorAction::ImportItems {
                rules: routing
                    || (!nodes
                        && (key.code == KeyCode::Char('I')
                            || key.modifiers.contains(KeyModifiers::SHIFT))),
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
        } else if config && key.code == KeyCode::Esc && editor.browsing() {
            Some(EditorAction::Suspend)
        } else {
            None
        };
        if let Some(action) = action {
            return self.client.editor_action(action);
        }
        if let Some(editor) = self.active_editor_mut() {
            if let Err(error) = editor.key(key) {
                self.notify_error(format!("{error:#}"));
            }
        }
        Input::Idle
    }

    pub(super) fn key_profiles_focus(&mut self, key: event::KeyEvent) -> Input {
        let count = self.rows().len();
        if count > 0 {
            self.selected_profile = self.selected_profile.min(count - 1);
        } else {
            self.selected_profile = 0;
        }
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        let no_ctrl_alt = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Up => self.selected_profile = self.selected_profile.saturating_sub(1),
            KeyCode::Char('k') if no_ctrl_alt => {
                self.selected_profile = self.selected_profile.saturating_sub(1)
            }
            KeyCode::Down => {
                self.selected_profile = (self.selected_profile + 1).min(count.saturating_sub(1))
            }
            KeyCode::Char('j') if no_ctrl_alt => {
                self.selected_profile = (self.selected_profile + 1).min(count.saturating_sub(1))
            }
            KeyCode::Home => self.selected_profile = 0,
            KeyCode::End => self.selected_profile = count.saturating_sub(1),
            KeyCode::Char('G') if no_ctrl_alt => self.selected_profile = count.saturating_sub(1),
            KeyCode::PageDown => {
                self.selected_profile = (self.selected_profile + self.profile_viewport.get().max(1))
                    .min(count.saturating_sub(1))
            }
            KeyCode::Char('d') if ctrl => {
                self.selected_profile = (self.selected_profile + self.profile_viewport.get().max(1))
                    .min(count.saturating_sub(1))
            }
            KeyCode::PageUp => {
                self.selected_profile = self
                    .selected_profile
                    .saturating_sub(self.profile_viewport.get().max(1))
            }
            KeyCode::Char('u') if ctrl => {
                self.selected_profile = self
                    .selected_profile
                    .saturating_sub(self.profile_viewport.get().max(1))
            }
            KeyCode::Char('n') if no_ctrl_alt => {
                let kind = self.default_kind;
                self.prompt(Prompt::AddName(kind));
            }
            KeyCode::Enter if self.selected().is_some() => return self.activate_selected(),
            KeyCode::Char(c) if self.selected().is_some() && no_ctrl_alt => {
                let operation = match c {
                    'e' => Operation::Edit,
                    'o' => Operation::Config,
                    'c' => {
                        return self
                            .client
                            .profile_action(crate::client::intents::ProfileAction::Toggle);
                    }
                    'r' => Operation::Reload,
                    'R' => Operation::Restart,
                    'd' => Operation::Remove,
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
        let label = crate::kit::theme::label();
        let mut text = Text::from(vec![
            Line::styled(row.instance.config.display().to_string(), label),
            Line::from(vec![
                Span::styled(format!("{}: ", t("State")), label),
                Span::styled(
                    t(&row.state).to_owned(),
                    Style::default().fg(crate::theme::state_color(&row.state)),
                ),
            ]),
            Line::from(vec![
                Span::styled("PID ", label),
                Span::raw(
                    row.pid
                        .map(|pid| pid.to_string())
                        .unwrap_or_else(|| "—".into()),
                ),
                Span::styled(format!(" · {} ", t("Uptime")), label),
                Span::raw(crate::client::format::duration(row.uptime)),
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
                    crate::kit::Panel::new(format!(" {} ", t("Help")))
                        .focused(true)
                        .block(),
                    true,
                );
            }
            self.render_background(f);
            return;
        }
        let content_area = self.render_frame(f);
        let list_page = self.page == PROFILES && self.editor.is_none() && self.viewer.is_none();
        let prompt_view = self
            .prompt
            .as_ref()
            .map(|prompt| self.prompt_detail(prompt, content_area.height));
        let detail_height = if let Some((_, height, _)) = &prompt_view {
            *height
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
        self.render_detail(f, chunks[1], list_page, prompt_view);
        self.render_confirm_popup(f);
        self.render_node_transfer(f);
        if let Some(view) = &self.overlays.diagnostics {
            crate::diagnostics::render(view, f, f.area());
        }
        if let Some(view) = &self.overlays.explanation {
            crate::explanation::render(view, f, f.area());
        }
        self.render_palette(f);
        self.render_page_help(f);
        self.render_background(f);
    }

    fn render_content(&self, f: &mut Frame<'_>, area: ratatui::layout::Rect) {
        if let Some(editor) = &self.editor {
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
                shell::NODES => self.render_nodes(f, area),
                shell::RULES => self.render_rules(f, area),
                _ => self.render_profiles(f, area),
            }
        }
    }

    fn prompt_detail(&self, prompt: &Prompt, content_height: u16) -> (Text<'static>, u16, bool) {
        if prompt.picker() {
            return (prompt.title().to_owned().into(), 3, true);
        }
        if prompt.confirmation() {
            let height = if self.prompt_error.is_some() { 4 } else { 3 };
            return (
                format!("{}\n{}", prompt.title(), Self::confirm_footer(prompt)).into(),
                height,
                true,
            );
        }
        let byte = self.prompt_byte();
        let combined = format!("{}▏{}", &self.input[..byte], &self.input[byte..]);
        let raw_lines: Vec<&str> = combined.split('\n').collect();
        let total = raw_lines.len();
        let err_lines = usize::from(self.prompt_error.is_some());
        let cursor_line = self.input[..byte].bytes().filter(|&b| b == b'\n').count();
        let title = if total > 1 {
            format!("{} ({})", prompt.title(), tr!("{} lines entered", total))
        } else {
            prompt.title().to_owned()
        };
        let mut lines = vec![Line::styled(
            title,
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(ratatui::style::Modifier::BOLD),
        )];
        let (height, wrap) = if total <= 1 {
            lines.push(Line::from(vec![
                Span::styled("› ", Style::default().fg(crate::kit::theme::FOCUS)),
                Span::raw(raw_lines[0].to_owned()),
            ]));
            if let Some(error) = &self.prompt_error {
                lines.push(Line::styled(
                    format!("{} {error}", crate::kit::theme::Tone::Danger.icon()),
                    Style::default().fg(Color::Red),
                ));
            }
            (3 + err_lines as u16, true)
        } else {
            let max_detail = (content_height / 2).max(4) as usize;
            let max_show = max_detail
                .saturating_sub(1 + err_lines)
                .clamp(1, 8)
                .min(total);
            let mut start = cursor_line.saturating_sub(max_show / 2);
            if start + max_show > total {
                start = total.saturating_sub(max_show);
            }
            let end = (start + max_show).min(total);
            for (idx, text) in raw_lines.iter().enumerate().take(end).skip(start) {
                let prefix = if idx == cursor_line {
                    Span::styled("› ", Style::default().fg(crate::kit::theme::FOCUS))
                } else {
                    Span::styled("│ ", Style::default().fg(Color::DarkGray))
                };
                lines.push(Line::from(vec![prefix, Span::raw((*text).to_owned())]));
            }
            if let Some(error) = &self.prompt_error {
                lines.push(Line::styled(
                    format!("{} {error}", crate::kit::theme::Tone::Danger.icon()),
                    Style::default().fg(Color::Red),
                ));
            }
            let max_allowed = content_height.saturating_sub(3).max(3) as usize;
            let computed = (1 + (end - start) + err_lines).clamp(3, max_allowed) as u16;
            (computed, false)
        };
        (Text::from(lines), height, wrap)
    }

    fn render_detail(
        &self,
        f: &mut Frame<'_>,
        area: ratatui::layout::Rect,
        list_page: bool,
        prompt_view: Option<(Text<'static>, u16, bool)>,
    ) {
        let (detail, wrap): (Text, bool) = if let Some((detail, _, wrap)) = prompt_view {
            (detail, wrap)
        } else if list_page {
            (self.selection_status(), true)
        } else {
            (Text::default(), true)
        };
        let widget = Paragraph::new(detail).style(if self.prompt.is_some() {
            Style::default().fg(Color::Yellow)
        } else {
            Style::default()
        });
        let widget = if wrap {
            widget.wrap(Wrap { trim: false })
        } else {
            widget
        };
        f.render_widget(widget, area);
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
                crate::kit::Panel::new(format!(" {} ", t("Page operations")))
                    .focused(true)
                    .hints(Line::from(crate::theme::key_hints(t(
                        "↑↓ scroll · ? / Esc close",
                    ))))
                    .block(),
                true,
            );
        }
    }
}

pub use crate::client::operations::action_description;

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
