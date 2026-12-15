mod background;
mod commands;
mod confirm;
mod drafts;
mod event_loop;
mod focus;
mod layers;
mod node_transfer;
mod operations;
mod pages;
mod shell;
mod startup;
pub(crate) use startup::{log_startup, run_silent};
mod terminal_export;
mod wizard;

pub(crate) fn preferred_terminal(home: &std::path::Path) -> String {
    crate::client::preferences::load(&home.join(crate::client::preferences::FILE))
        .0
        .terminal
}

use crate::client::{preferences::MotionMode, state::*};
use crate::editor::Editor;
use crate::kit::tokens::{self, Depth, Role};
use crate::kit::{TerminalOptions, TerminalSession};
use crate::logs;
use crate::protocol::*;
use crate::{i18n::t, tr};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    layout::{Constraint, Direction, Layout},
    style::{Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Paragraph, Wrap},
    Frame,
};
use std::{
    cell::Cell,
    path::PathBuf,
    time::{Duration, Instant},
};

fn no_color_disabled(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_none_or(|v| v.is_empty())
}

fn detect_colors() -> Option<u16> {
    if cfg!(test) {
        Some(u16::MAX)
    } else {
        no_color_disabled(std::env::var_os("NO_COLOR").as_deref())
            .then(crossterm::style::available_color_count)
    }
}

pub(crate) struct Ui {
    pub(crate) client: Client,
    pub(super) scroll: u16,
    pub(super) help_scroll: Option<u16>,
    synced_help_open: bool,
    synced_scroll_reset_epoch: u64,
    focus: focus::Focus,
    motion: Cell<MotionMode>,
    frame_epoch: Instant,
    frame_interval: Duration,
    pub(crate) detected_colors: Option<u16>,
    palette: Option<shell::Palette>,
    pub(super) profile_viewport: Cell<usize>,
    pub(super) overview_cursor: usize,
    hits: std::cell::RefCell<crate::kit::HitMap<shell::Target>>,
    task_view: background::TaskView,
    pub(super) settings_cursor: usize,
    pub(super) settings_scroll: Cell<usize>,
    pub(super) wizard_takeover_cursor: usize,
    pub(super) rule_sim_focus: bool,
    pub(super) remedy_detail_open: bool,
    pub(super) confirm_focus: usize,
    pub(super) nettool_index: usize,
    pub(super) conn_detail_sheet: bool,
    pub(super) dns_detail_sheet: bool,
    pub(super) previous_page: usize,
    /// Mouse capture change for the event loop, which owns the terminal.
    pub(super) mouse_request: Option<bool>,
    pub(super) quit_after_save: bool,
    pub(super) quit_confirmed: bool,
    pub(super) vim_g: bool,
    pub(super) forced_unicode: Option<bool>,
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
    pub(crate) fn new() -> Self {
        let remote =
            std::env::var_os("SSH_CONNECTION").is_some() || std::env::var_os("SSH_TTY").is_some();
        let detected_colors = detect_colors();
        let client = Client::new();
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
            palette: None,
            profile_viewport: Cell::new(1),
            overview_cursor: 0,
            hits: Default::default(),
            task_view: Default::default(),
            settings_cursor: 0,
            settings_scroll: Cell::new(0),
            wizard_takeover_cursor: 0,
            rule_sim_focus: false,
            remedy_detail_open: false,
            confirm_focus: 0,
            nettool_index: 0,
            conn_detail_sheet: false,
            dns_detail_sheet: false,
            previous_page: shell::OVERVIEW,
            mouse_request: None,
            quit_after_save: false,
            quit_confirmed: false,
            vim_g: false,
            forced_unicode: None,
        }
    }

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

    pub(super) fn set_help_scroll(&mut self, value: Option<u16>) {
        self.help_scroll = value;
        self.synced_help_open = value.is_some();
        self.client.overlays.help_open = self.synced_help_open;
    }

    pub(super) fn submit_prompt(&mut self, input: String) -> Input {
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

    pub(super) fn motion_mode(&self) -> MotionMode {
        self.motion.get()
    }

    pub(super) fn spinner(&self) -> &'static str {
        const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        if self.motion.get() != MotionMode::Normal || !tokens::active().unicode {
            return tokens::glyphs().ellipsis;
        }
        let step = (self.frame_epoch.elapsed().as_millis() / 80) as usize;
        FRAMES[step % FRAMES.len()]
    }

    pub(super) fn load_preferences(&mut self, path: PathBuf) {
        self.client.load_preferences(path);
        self.apply_preferences(None);
    }

    pub(super) fn change_preferences(&mut self, change: impl FnOnce(&mut crate::client::preferences::Preferences)) -> bool {
        let previous = self.client.preferences.clone();
        let changed = self.client.change_preferences(change);
        self.apply_preferences(Some(&previous));
        changed
    }

    pub(super) fn apply_preferences(
        &mut self,
        previous: Option<&crate::client::preferences::Preferences>,
    ) {
        let effects = crate::client::settings::effects(previous, &self.client.preferences);
        if let Some(motion) = effects.motion {
            self.motion.set(motion);
        }
        if let Some(mouse) = effects.mouse {
            self.mouse_request = Some(mouse);
        }
    }

    pub(super) fn runtime_rates_available(&self) -> bool {
        self.client.live_rates_available()
    }

    pub(super) fn accept_runtime(&mut self, name: String, snapshot: astra_model::runtime::Snapshot) {
        self.client.accept_runtime_view(
            name,
            astra_model::runtime::RuntimeView {
                snapshot,
                telemetry: None,
            },
        );
    }

    pub(super) fn expire_connection_highlights(&mut self) -> bool {
        self.client.expire_connection_highlights()
    }

    pub(super) fn toggle_live_pause(&mut self) -> Input {
        self.client.toggle_live_pause()
    }

    pub(super) fn open_runtime_group(&mut self) {
        self.client.open_runtime_group();
        if self.runtime_picker.is_some() {
            self.focus.region = focus::Region::Secondary;
        }
    }

    pub(super) fn key(&mut self, key: event::KeyEvent) -> Input {
        self.sync_overlays();
        let out = self.key_with_layers(key);
        self.sync_overlays();
        out
    }

    pub(super) fn paste(&mut self, text: &str) {
        self.sync_overlays();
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
        if self.overlays.explanation.is_some()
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
    }

    pub(super) fn key_text_prompt(&mut self, key: event::KeyEvent) -> Input {
        let multiline = self
            .prompt
            .as_ref()
            .is_some_and(Prompt::allows_multiline_input);
        if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('u') {
            self.input.clear();
            self.input_cursor = 0;
            self.prompt_error = None;
            self.overlays.prefilled_input = false;
            return Input::Idle;
        }
        match key.code {
            KeyCode::Enter
                if multiline
                    && key
                        .modifiers
                        .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
            {
                let byte = self.prompt_byte();
                self.input.insert(byte, '\n');
                self.input_cursor += 1;
                self.prompt_error = None;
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
        if ctrl && key.code == KeyCode::Char('t') && editor.browsing() && !nodes {
            if let Some(editor) = &self.editor {
                let name = editor.name.clone();
                self.prompt(Prompt::Explain(name));
                return Input::Idle;
            }
            return self.explain_active_route();
        }
        let action = if (config || nodes) && editor.requests_subscription_update(key) {
            Some(EditorAction::UpdateSubscriptions)
        } else if config && editor.browsing() && editor.requests_migrate_subscriptions(key) {
            Some(EditorAction::MigrateSubscriptions)
        } else if config && editor.browsing() && editor.requests_split_inline_nodes(key) {
            Some(EditorAction::SplitInlineNodes)
        } else if nodes && editor.browsing() && no_ctrl_alt && key.code == KeyCode::Char('a') {
            Some(EditorAction::AttachNodeFile)
        } else if nodes && editor.browsing() && no_ctrl_alt && key.code == KeyCode::Char('S') {
            Some(EditorAction::AddSubscriptionNodeFile)
        } else if nodes && editor.browsing() && no_ctrl_alt && key.code == KeyCode::Char('d') {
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

    pub(super) fn draw(&self, terminal: &mut crate::kit::Screen) -> Result<()> {
        crate::kit::frame::draw(terminal, |frame| {
            self.render(frame);
        })?;
        Ok(())
    }

    /// Resolve active design tokens once per frame and render the complete UI.
    pub(crate) fn render(&self, f: &mut Frame<'_>) {
        let area = f.area();
        let mut pal = tokens::resolve(&self.preferences, self.detected_colors, area.width);
        if let Some(u) = self.forced_unicode {
            pal.unicode = u;
        }
        tokens::set_active(pal);
        self.hits.borrow_mut().clear();

        // Viewport minimum size guard (< 60 cols or < 16 rows per DESIGN.md §5.1).
        if area.width < 60 || area.height < 16 {
            crate::kit::state::render_too_small(f, area);
            self.apply_monochrome_pass(f, pal.depth);
            return;
        }

        let content_area = self.render_frame(f);
        let prompt_view = self
            .prompt
            .as_ref()
            .filter(|p| !p.confirmation() && !p.picker())
            .map(|prompt| self.prompt_detail(prompt, content_area.height));
        let detail_height = prompt_view.as_ref().map_or(0, |(_, h, _)| *h);
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(3), Constraint::Length(detail_height)])
            .split(content_area);

        if let Some(editor) = &self.editor {
            crate::editor::render(editor, f, chunks[0]);
        } else {
            self.render_active_page(f, chunks[0]);
        }

        if let Some((detail, _, wrap)) = prompt_view {
            let mut widget = Paragraph::new(detail).style(pal.sunken_style());
            if wrap {
                widget = widget.wrap(Wrap { trim: false });
            }
            f.render_widget(widget, chunks[1]);
        }

        // Render modal sheets, drawers, dialogs, palette, and help in precedence order.
        self.render_background(f);
        if let Some(view) = &self.overlays.explanation {
            let sheet = crate::kit::overlay::sheet_rect(chunks[0]);
            crate::explanation::render(view, f, sheet);
        }
        self.render_history_picker(f);
        self.render_chain_editor(f);
        self.render_wizard(f);
        self.render_node_transfer(f);
        self.render_confirm_popup(f);
        self.render_palette(f);
        if let Some(scroll) = self.help_scroll {
            crate::help::render_keymap_overlay(f, f.area(), scroll);
        }

        self.apply_monochrome_pass(f, pal.depth);
    }

    fn apply_monochrome_pass(&self, f: &mut Frame<'_>, depth: Depth) {
        if depth != Depth::Monochrome {
            return;
        }
        for cell in &mut f.buffer_mut().content {
            let (fg, bg, modifier) =
                tokens::degrade_cell_monochrome(cell.fg, cell.bg, cell.modifier);
            cell.fg = fg;
            cell.bg = bg;
            cell.modifier = modifier;
        }
    }

    fn prompt_detail(&self, prompt: &Prompt, content_height: u16) -> (Text<'static>, u16, bool) {
        let pal = tokens::active();
        let g = pal.glyphs();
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
            pal.fg(Role::Warning).add_modifier(Modifier::BOLD),
        )];
        let (height, wrap) = if total <= 1 {
            lines.push(Line::from(vec![
                Span::styled(format!("{} ", g.chevron_r), pal.fg(Role::Accent)),
                Span::styled(raw_lines[0].to_owned(), pal.fg(Role::Text)),
            ]));
            if let Some(error) = &self.prompt_error {
                lines.push(Line::styled(
                    format!("{} {error}", g.fail),
                    pal.fg(Role::Danger),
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
            for (idx, text_line) in raw_lines.iter().enumerate().take(end).skip(start) {
                let prefix = if idx == cursor_line {
                    Span::styled(format!("{} ", g.chevron_r), pal.fg(Role::Accent))
                } else {
                    Span::styled(format!("{} ", g.vbar), pal.fg(Role::TextFaint))
                };
                lines.push(Line::from(vec![
                    prefix,
                    Span::styled((*text_line).to_owned(), pal.fg(Role::Text)),
                ]));
            }
            if let Some(error) = &self.prompt_error {
                lines.push(Line::styled(
                    format!("{} {error}", g.fail),
                    pal.fg(Role::Danger),
                ));
            }
            let max_allowed = content_height.saturating_sub(3).max(3) as usize;
            let computed = (1 + (end - start) + err_lines).clamp(3, max_allowed) as u16;
            (computed, false)
        };
        (Text::from(lines), height, wrap)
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
#[path = "test/ui_test_rpc_test.rs"]
mod test_rpc;

#[cfg(test)]
#[path = "test/snapshot_test.rs"]
mod snapshot_tests;
