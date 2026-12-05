//! Shared frame matching the GUI: status bar, page bar, hint line and command palette.
//! Every page except Profiles follows the active profile, the selected proxy instance.
use super::dashboard::{Target, BLUE, MUTED};
use super::*;

use astra_model::runtime::Mode;
use ratatui::{layout::Rect, style::Modifier};

pub use crate::client::navigation::{
    CONNECTIONS, DNS, LOGS, NODES, OVERVIEW, PAGES, PROFILES, PROXIES, RULES, SETTINGS,
};

pub(super) fn page_at(index: usize) -> usize {
    PAGES[index.min(PAGES.len() - 1)].0
}

pub(super) fn page_position(page: usize) -> usize {
    PAGES.iter().position(|&(id, _)| id == page).unwrap_or(0)
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) enum PaletteFocus {
    #[default]
    Search,
    List,
}

#[derive(Clone)]
pub(super) struct Palette {
    pub(super) query: String,
    pub(super) cursor: usize,
    pub(super) selected: usize,
    pub(super) focus: PaletteFocus,
    pub(super) viewport_height: std::cell::Cell<u16>,
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            query: String::new(),
            cursor: 0,
            selected: 0,
            focus: PaletteFocus::Search,
            viewport_height: std::cell::Cell::new(1),
        }
    }
}

impl Palette {
    fn byte(&self) -> usize {
        self.query
            .char_indices()
            .nth(self.cursor)
            .map_or(self.query.len(), |(index, _)| index)
    }

    pub(super) fn insert(&mut self, text: &str) {
        self.focus = PaletteFocus::Search;
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        self.query.insert_str(self.byte(), &text);
        self.cursor += text.chars().count();
        self.selected = 0;
    }
}

use crate::client::palette::Entry;

pub use crate::client::format::duration;

impl Ui {
    fn palette_entries_in(&self, language: crate::i18n::Language) -> Vec<Entry> {
        self.client.palette_entries_in(language)
    }

    fn palette_matches(&self) -> Vec<Entry> {
        use crate::client::i18n::{language, Language};
        let query = self.palette.as_ref().map_or("", |p| p.query.as_str());
        let current = language();
        let entries = self.palette_entries_in(current);
        if query.trim().is_empty() {
            return entries;
        }
        let english_entries = self.palette_entries_in(Language::English);
        crate::client::palette::filter_and_rank_entries(entries, english_entries, current, query)
    }

    pub(super) fn command_help(&self) -> String {
        let mut text = commands::help();
        text.push_str(&format!(
            "\n{}\n",
            t("Page and profile actions · F2 / Ctrl-K opens these commands")
        ));
        for entry in self
            .palette_entries_in(crate::i18n::language())
            .into_iter()
            .filter(|entry| entry.scope != "General")
        {
            text.push_str(&format!(
                "{}  {}{}\n",
                entry.key,
                entry.label,
                entry
                    .unavailable
                    .map(|reason| format!(" ({})", t(reason)))
                    .unwrap_or_default()
            ));
        }
        text
    }

    pub(super) fn palette_run(&mut self, index: usize) -> Input {
        let Some(entry) = self.palette_matches().into_iter().nth(index) else {
            return Input::Idle;
        };
        if entry.unavailable.is_some() {
            return self.client.run_palette_entry(entry);
        }
        self.palette = None;
        self.focus = Default::default();
        match self.client.run_palette_entry(entry) {
            Input::Frontend(id) => self.run_command(id),
            input => input,
        }
    }

    /// Page switching is allowed whenever no dialog, editor or text input owns the keyboard.
    pub(super) fn can_switch_page(&self) -> bool {
        self.active_editor().is_none_or(Editor::browsing)
            && self.prompt.is_none()
            && self.overlays.diagnostics.is_none()
            && self.overlays.explanation.is_none()
            && self.help_scroll.is_none()
            && self.palette.is_none()
            && self.overlays.monitor.is_none()
            && self.viewer.as_ref().is_none_or(logs::Viewer::browsing)
    }

    /// Keys shared by every page; `None` lets the page handle the key.
    pub(super) fn page_key(&mut self, key: event::KeyEvent) -> Option<Input> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if key.code == KeyCode::Char('/') && !control && !key.modifiers.contains(KeyModifiers::ALT)
        {
            match self.page {
                PROXIES | PROFILES => {
                    let page = self.page;
                    self.prompt(Prompt::Find(page));
                    return Some(Input::Idle);
                }
                NODES => return Some(self.node_search()),
                RULES => return Some(self.rule_search()),
                CONNECTIONS => {
                    self.live_state.connection_filtering = true;
                    return Some(Input::Idle);
                }
                _ => {}
            }
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return None;
        }
        if let KeyCode::Char(c @ '1'..='9') = key.code {
            return Some(self.navigate(page_at(c as usize - '1' as usize)));
        }
        if self.page == PROFILES || self.viewer.is_some() {
            return None;
        }
        if self.kind == Kind::Server {
            return self.server_key(key);
        }
        Some(match (self.page, key.code) {
            (_, KeyCode::Char('q')) => self.run_command(commands::Id::Quit),
            (_, KeyCode::Char('c')) => self.toggle_active(),
            (page, KeyCode::Char('r')) if !matches!(page, NODES | RULES) => {
                self.active_operation(Operation::Reload)
            }
            (page, KeyCode::Char('R')) if !matches!(page, NODES | RULES) => {
                self.active_operation(Operation::Restart)
            }
            (_, KeyCode::Char('U')) => self.active_operation(Operation::UpdateSubscriptions),
            (OVERVIEW | PROXIES, KeyCode::Char('e')) => self.active_operation(Operation::Edit),
            (OVERVIEW | PROXIES, KeyCode::Char('D')) => {
                self.active_operation(Operation::Diagnostics)
            }
            (OVERVIEW | PROXIES, KeyCode::Char('N')) => self.active_operation(Operation::NetTools),
            (NODES, KeyCode::Char('[')) => self.cycle_node_source(-1),
            (NODES, KeyCode::Char(']')) => self.cycle_node_source(1),
            (NODES, KeyCode::Char('A')) => {
                self.editor_action(crate::client::intents::EditorAction::AttachNodeFile)
            }
            (NODES, KeyCode::Char('S')) => {
                self.editor_action(crate::client::intents::EditorAction::AddSubscriptionNodeFile)
            }
            (NODES, KeyCode::Char('X')) => {
                self.editor_action(crate::client::intents::EditorAction::DetachNodeFile)
            }
            (RULES, KeyCode::Char('t')) => self.explain_active_route(),
            (LOGS, KeyCode::Enter | KeyCode::Char('[')) => match self.log_source() {
                Some(name) => self.open_logs(name),
                None => Input::Idle,
            },
            _ => return None,
        })
    }

    /// `[` and page numbers while a log is open on the Logs page.
    pub(super) fn viewer_page_key(&mut self, key: event::KeyEvent) -> Option<Input> {
        if self.page != LOGS
            || !self.viewer.as_ref().is_some_and(logs::Viewer::browsing)
            || key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return None;
        }
        match key.code {
            KeyCode::Char('[') => {
                let name = self.log_source()?;
                Some(self.open_logs(name))
            }
            KeyCode::Char(c @ '1'..='9') => Some(self.navigate(page_at(c as usize - '1' as usize))),
            _ => None,
        }
    }

    pub(super) fn palette_key(&mut self, key: event::KeyEvent) -> Input {
        let count = self.palette_matches().len();
        let palette = self.palette.as_mut().unwrap();
        if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
            palette.focus = match palette.focus {
                PaletteFocus::Search => PaletteFocus::List,
                PaletteFocus::List => PaletteFocus::Search,
            };
            return Input::Idle;
        }
        let page_size = usize::from(palette.viewport_height.get().max(1));
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        let list_mode = palette.focus == PaletteFocus::List;
        match key.code {
            KeyCode::Esc => self.palette = None,
            KeyCode::Char('k') if ctrl => self.palette = None,
            KeyCode::Down => palette.selected = (palette.selected + 1).min(count.saturating_sub(1)),
            KeyCode::Char('j') if list_mode && key.modifiers.is_empty() => {
                palette.selected = (palette.selected + 1).min(count.saturating_sub(1))
            }
            KeyCode::Up => palette.selected = palette.selected.saturating_sub(1),
            KeyCode::Char('k') if list_mode && key.modifiers.is_empty() => {
                palette.selected = palette.selected.saturating_sub(1)
            }
            KeyCode::PageDown => {
                palette.selected = (palette.selected + page_size).min(count.saturating_sub(1))
            }
            KeyCode::Char('d') if ctrl => {
                palette.selected = (palette.selected + page_size).min(count.saturating_sub(1))
            }
            KeyCode::PageUp => palette.selected = palette.selected.saturating_sub(page_size),
            KeyCode::Char('u') if ctrl && list_mode => {
                palette.selected = palette.selected.saturating_sub(page_size)
            }
            KeyCode::Home if palette.focus == PaletteFocus::List => palette.selected = 0,
            KeyCode::End if palette.focus == PaletteFocus::List => {
                palette.selected = count.saturating_sub(1)
            }
            KeyCode::Char('G') if list_mode => palette.selected = count.saturating_sub(1),
            KeyCode::Left if palette.focus == PaletteFocus::Search => {
                palette.cursor = palette.cursor.saturating_sub(1)
            }
            KeyCode::Right if palette.focus == PaletteFocus::Search => {
                palette.cursor = (palette.cursor + 1).min(palette.query.chars().count())
            }
            KeyCode::Home => palette.cursor = 0,
            KeyCode::End => palette.cursor = palette.query.chars().count(),
            KeyCode::Backspace if palette.focus == PaletteFocus::Search && palette.cursor > 0 => {
                palette.cursor -= 1;
                palette.query.remove(palette.byte());
                palette.selected = 0;
            }
            KeyCode::Delete
                if palette.focus == PaletteFocus::Search
                    && palette.cursor < palette.query.chars().count() =>
            {
                palette.query.remove(palette.byte());
                palette.selected = 0;
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                palette.query.clear();
                palette.cursor = 0;
                palette.selected = 0;
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                palette.insert(&c.to_string());
            }
            KeyCode::Enter => {
                let index = palette.selected;
                return self.palette_run(index);
            }
            _ => {}
        }
        Input::Idle
    }

    /// Status bar, page bar and hint line; returns the page content area.
    pub(super) fn render_frame(&self, f: &mut Frame<'_>) -> Rect {
        let area = f.area();
        let rows = Layout::vertical([
            Constraint::Length(if self.kind == Kind::Server { 1 } else { 2 }),
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(area);
        self.render_status_bar(f, rows[0]);
        self.render_page_bar(f, rows[1]);
        let (content, hint) = (rows[2], rows[3]);
        // This page's keys, whole entries only; results live in the status line below.
        let global = Line::from(crate::theme::key_hints(t("F2 / Ctrl-K commands · F1 help")));
        let global_width = global.width() as u16;
        let hints = if hint.width >= global_width + 22 {
            f.render_widget(
                Paragraph::new(global),
                Rect::new(
                    hint.right() - global_width,
                    hint.y,
                    global_width,
                    hint.height,
                ),
            );
            Rect::new(hint.x, hint.y, hint.width - global_width - 2, hint.height)
        } else {
            hint
        };
        let chip = [
            Span::styled("[", crate::kit::theme::separator()),
            Span::styled(self.focus_label(), crate::kit::theme::label()),
            Span::styled("]", crate::kit::theme::separator()),
            Span::raw(" "),
        ];
        let chip_width: usize = chip.iter().map(Span::width).sum();
        let page_hints = format!("{} · {}", t("Tab focus"), self.hint().trim_start());
        let mut spans = Vec::new();
        if (hints.width as usize) > chip_width {
            spans.extend(chip);
            let remaining = (hints.width as usize).saturating_sub(chip_width);
            spans.extend(crate::theme::key_hints_fit(
                &page_hints,
                remaining,
                t("F1 more"),
            ));
        } else {
            spans.extend(crate::theme::key_hints_fit(
                &page_hints,
                hints.width as usize,
                t("F1 more"),
            ));
        }
        f.render_widget(Paragraph::new(Line::from(spans)), hints);
        content
    }

    /// The same two header rows on every page: profile, mode and exit with upload
    /// rates; listeners, switches and telemetry health with download rates.
    fn render_status_bar(&self, f: &mut Frame<'_>, area: Rect) {
        if self.kind == Kind::Server {
            self.render_server_header(f, area);
            return;
        }
        if area.width == 0 || area.height == 0 {
            return;
        }
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let muted = crate::kit::theme::label();
        let dark = crate::kit::theme::separator();
        let sep = || Span::styled(" │ ", dark);
        let brand = vec![Span::styled(" Astra", bold.fg(BLUE)), sep()];
        let Some(row) = self.active_core() else {
            let mut spans = brand;
            spans.push(Span::styled(
                t("No profile yet · 8 then n to create one"),
                muted,
            ));
            f.render_widget(Paragraph::new(Line::from(spans)), area);
            return;
        };
        let failed = row.state.starts_with("Exited")
            || row.state.starts_with("Unresponsive")
            || row.state.starts_with("Failed");
        let (dot, color, state) = if failed {
            ("●", Color::Red, t("Failed"))
        } else if row.pid.is_some() {
            ("●", Color::Green, t("Profile connected"))
        } else {
            ("○", MUTED, t("Not connected"))
        };
        let live = self.live();
        let width = |spans: &[Span]| spans.iter().map(Span::width).sum::<usize>();

        // Row one, richest first: a narrow terminal drops the exit IP, uptime,
        // intermediate hops, the state word, the exit and finally the mode.
        let mut connect = (0, 0);
        let first = |level: usize, connect: &mut (usize, usize)| {
            let mut spans = brand.clone();
            connect.0 = width(&spans);
            spans.push(Span::styled(format!("{dot} "), Style::default().fg(color)));
            spans.push(Span::styled(row.instance.name.clone(), bold));
            if level < 4 {
                spans.push(Span::styled(
                    format!(" {state}"),
                    Style::default().fg(color),
                ));
            }
            if level < 2 && row.pid.is_some() {
                spans.push(Span::styled(format!(" {}", duration(row.uptime)), muted));
            }
            connect.1 = width(&spans);
            if level >= 6 {
                return spans;
            }
            spans.push(sep());
            let Some(snapshot) = live else {
                spans.push(Span::styled(
                    format!("{} {}", self.spinner(), t("Waiting for runtime data…")),
                    muted,
                ));
                return spans;
            };
            let (mode, mode_color) = match snapshot.mode {
                Mode::Rule => ("Rule", Color::Cyan),
                Mode::Global => ("Global", BLUE),
                Mode::Direct => ("Direct", Color::Green),
            };
            spans.push(Span::styled(t(mode), bold.fg(mode_color)));
            let (chain, _, _) = live::exit_chain(snapshot);
            if level >= 5 {
                return spans;
            }
            if !chain.is_empty() {
                spans.push(Span::styled(format!(" {} ", t("Exit")), muted));
                let skip = if level < 3 { 0 } else { chain.len() - 1 };
                for (index, hop) in chain.iter().enumerate().skip(skip) {
                    if index > skip {
                        spans.push(Span::styled(" ▸ ", dark));
                    }
                    spans.push(if index + 1 == chain.len() {
                        Span::styled(hop.clone(), bold.fg(BLUE))
                    } else {
                        Span::raw(hop.clone())
                    });
                }
                // Shared rule: a known result always shows (every connect and
                // switch probes once); an enabled setting keeps its place.
                let exit = chain.last().map(String::as_str).unwrap_or_default();
                let (ip, latency) = self.exit_probe_fields(&row.instance.name, exit);
                let mut fields = vec![];
                if let Some(ip) = ip.filter(|_| level < 1) {
                    fields.push(Span::styled(format!("ip: {ip}"), muted));
                }
                if let Some(latency) = latency {
                    use crate::client::overview::ExitLatency;
                    fields.push(match latency {
                        ExitLatency::Measured(ms) => live::delay_span(Some(ms), Some(true)),
                        ExitLatency::Failed => live::delay_span(None, Some(false)),
                        ExitLatency::Pending => live::delay_span(None, None),
                    });
                }
                if !fields.is_empty() {
                    spans.push(Span::styled(" (", muted));
                    for (index, field) in fields.into_iter().enumerate() {
                        if index > 0 {
                            spans.push(Span::styled(" | ", muted));
                        }
                        spans.push(field);
                    }
                    spans.push(Span::styled(")", muted));
                }
            }
            spans.push(sep());
            spans
        };
        // Row two: listeners, every switch, then telemetry health; narrow terminals
        // drop the health, then the off switches, then the listeners.
        let listeners = self
            .details
            .get(&row.instance.name)
            .map(|details| details.listeners.join(" · "))
            .unwrap_or_default();
        let second = |level: usize| {
            let mut spans = vec![Span::raw(" ")];
            if level < 3 && !listeners.is_empty() {
                spans.push(Span::raw(listeners.clone()));
                spans.push(Span::raw("  "));
            }
            if let Some(snapshot) = live {
                let switches = [
                    (t("System proxy"), snapshot.system_proxy),
                    ("TUN", snapshot.tun),
                    ("LAN", snapshot.allow_lan),
                ];
                for (label, on) in switches.iter().filter(|(_, on)| level < 2 || *on) {
                    spans.push(Span::styled(
                        format!("{} {label}  ", if *on { "●" } else { "○" }),
                        if *on {
                            Style::default().fg(Color::Green)
                        } else {
                            muted
                        },
                    ));
                }
            }
            if level < 1 {
                spans.push(Span::styled(
                    format!("    {}", self.runtime_health()),
                    muted,
                ));
            }
            spans
        };
        const LEVELS: [usize; 2] = [6, 3];
        // Rates share one format on both rows so the columns line up. Out of room,
        // they switch to P / D labels, then short numbers (while the rows drop
        // detail), and are left out only when even that cannot fit.
        let rates = |row: usize, variant: usize| {
            // Shown as — before runtime data arrives so the columns never jump.
            if variant < 3 {
                self.rate_spans(row, variant >= 2, variant >= 1)
            } else {
                vec![]
            }
        };
        let fits =
            |left: &[Span], right: &[Span]| width(left) + width(right) <= area.width as usize;
        // Rates may push out the IP, uptime, middle hops and off switches, but
        // never the state, the exit node or the switches that are on.
        let deepest = |row: usize, variant: usize| match variant {
            0 | 1 => 0,
            2 => [3, 2][row],
            _ => LEVELS[row],
        };
        let fitting_level = |row: usize, variant: usize, connect: &mut (usize, usize)| {
            let right = rates(row, variant);
            (0..=deepest(row, variant)).find(|&level| {
                let left = if row == 0 {
                    first(level, connect)
                } else {
                    second(level)
                };
                fits(&left, &right)
            })
        };
        let variant = (0..3)
            .find(|&variant| {
                fitting_level(0, variant, &mut connect).is_some()
                    && (area.height < 2 || fitting_level(1, variant, &mut connect).is_some())
            })
            .unwrap_or(3);
        let pick = |row: usize, build: &mut dyn FnMut(usize) -> Vec<Span<'static>>| {
            let right = rates(row, variant);
            let mut left = (0..=LEVELS[row])
                .map(&mut *build)
                .find(|left| fits(left, &right))
                .unwrap_or_else(|| build(LEVELS[row]));
            // The trailing separator only leads into the rates.
            if right.is_empty() && left.last().is_some_and(|span| span.content == " │ ") {
                left.pop();
            }
            (left, right)
        };
        let (left, right) = pick(0, &mut |level| first(level, &mut connect));
        // `connect` now spans the profile segment of the row actually drawn.
        let (start, end) = connect;
        Self::render_right_aligned(f, Rect::new(area.x, area.y, area.width, 1), left, right);
        // Clicking the profile segment connects or disconnects, like the GUI switch.
        self.hit(
            Rect::new(area.x + start as u16, area.y, (end - start) as u16, 1).intersection(area),
            Target::Connect,
        );
        if area.height >= 2 {
            let (left, right) = pick(1, &mut |level| second(level));
            Self::render_right_aligned(
                f,
                Rect::new(area.x, area.y + 1, area.width, 1),
                left,
                right,
            );
        }
    }

    fn render_page_bar(&self, f: &mut Frame<'_>, area: Rect) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let mut x = area.x + 1;
        let row_width = |labels: &[String]| -> usize {
            1 + labels
                .iter()
                .map(|label| crate::kit::text::width(label))
                .sum::<usize>()
                + labels.len().saturating_sub(1)
        };
        let full: Vec<String> = PAGES
            .iter()
            .enumerate()
            .map(|(i, (_, title))| format!(" {} {} ", i + 1, t(title)))
            .collect();
        let labels = if row_width(&full) <= area.width as usize {
            full
        } else {
            let short: Vec<String> = PAGES
                .iter()
                .enumerate()
                .map(|(i, &(page, _))| {
                    let short_name = t(crate::client::navigation::PAGE_SHORT_NAMES[i]);
                    if page == self.page {
                        format!(" {} {} ", i + 1, short_name)
                    } else {
                        format!("{} {}", i + 1, short_name)
                    }
                })
                .collect();
            if row_width(&short) <= area.width as usize {
                short
            } else {
                PAGES
                    .iter()
                    .enumerate()
                    .map(|(i, &(page, title))| {
                        if page == self.page {
                            format!(" {} {} ", i + 1, t(title))
                        } else {
                            format!(" {} ", i + 1)
                        }
                    })
                    .collect()
            }
        };
        for (&(page, _), label) in PAGES.iter().zip(labels) {
            if x >= area.right() {
                break;
            }
            let width = crate::kit::text::width(&label) as u16;
            let rect = Rect::new(x, area.y, width, 1).intersection(area);
            f.render_widget(
                Paragraph::new(label).style(crate::kit::theme::tab(page == self.page)),
                rect,
            );
            self.hit(rect, Target::Page(page));
            x = x.saturating_add(width + 1);
        }
    }

    fn hint(&self) -> String {
        if let Some(prompt) = self.prompt.as_ref().filter(|p| p.confirmation()) {
            return format!(" {}", Self::confirm_footer(prompt));
        }
        let text = if self.palette.is_some() {
            "↑↓ select · Enter run · Esc close · type to filter"
        } else if self
            .prompt
            .as_ref()
            .is_some_and(Prompt::allows_multiline_input)
        {
            "Enter confirm · Shift/Alt+Enter or Ctrl+J newline · Esc cancel · Ctrl-U clear"
        } else if self.prompt.is_some() {
            "Enter confirm · Esc cancel · Ctrl-U clear"
        } else if self.editor.is_some() {
            "Enter edit · Space toggle · c connect/stop · Ctrl-S save · Ctrl-Z/Y undo/redo · Esc leave"
        } else if self.editing_nodes() {
            "n add node · Enter edit · d delete · [ ] source · A attach · S sub · X detach · Ctrl-I import · Ctrl-S save"
        } else if self.editing_routing() {
            "n add rule · Enter edit · d delete · K/J move · / search · t test route · c connect/stop · Ctrl-S save"
        } else if self.viewer.is_some() {
            "m memory limit · End bottom · / search · f filter · v level · Space pause · Esc close · ? all keys"
        } else if self.runtime_picker.is_some() {
            "↑↓ member · Enter select · / find · t test · Esc groups"
        } else {
            match self.page {
                OVERVIEW => "e edit · D diagnostics · N net tools · ? help",
                PROXIES => "↑↓ group · Enter members · / find · t test · D node tests · U update subscriptions",
                CONNECTIONS => "↑↓ select · / filter · x close · X close all · Esc clear filter",
                DNS => "↑↓ select · Enter details · / filter · Space pause · Esc back",
                NODES => "e edit nodes · [ ] source · A attach · S sub · X detach · / search",
                RULES => "t test a route · / search rules",
                LOGS => "Enter open · [ core log · F7 TUI log",
                SETTINGS => "↑↓ select · ←→ change · PgUp/PgDn scroll · Home top · r refresh",
                _ => "↑↓ select · Enter use · e edit · o config · c start/stop · r reload · R restart · n new · d remove",
            }
        };
        format!(" {}", t(text))
    }

    pub(super) fn render_palette(&self, f: &mut Frame<'_>) {
        let Some(palette) = &self.palette else {
            return;
        };
        let entries = self.palette_matches();
        let area = f.area();
        let content_height = (entries.len() as u16 + 2).clamp(4, 20);
        let popup = crate::kit::layout::popup(
            area,
            72,
            content_height,
            crate::kit::layout::Anchor::UpperThird,
        );
        f.render_widget(Clear, popup);
        let mut bottom_spans = vec![Span::raw(" ")];
        bottom_spans.extend(crate::theme::key_hints_fit(
            t("↑↓ select · Enter run · Tab list · Esc close"),
            popup.width.saturating_sub(4) as usize,
            t("F1 more"),
        ));
        bottom_spans.push(Span::raw(" "));
        let inner = crate::kit::Panel::new(format!(" {} · {} ", t("Commands"), entries.len()))
            .focused(true)
            .hints(Line::from(bottom_spans))
            .render(f, popup);
        let rows = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
        ])
        .split(inner);
        palette.viewport_height.set(rows[2].height);
        let cursor = palette.byte();
        f.render_widget(
            Paragraph::new(format!(
                "› {}{}{}",
                &palette.query[..cursor],
                if palette.focus == PaletteFocus::Search {
                    "▏"
                } else {
                    ""
                },
                &palette.query[cursor..]
            ))
            .style(if palette.focus == PaletteFocus::Search {
                Style::default().fg(crate::kit::theme::FOCUS)
            } else {
                Style::default()
            }),
            rows[0],
        );
        let show_columns = inner.width >= 40;
        let content_width = rows[2].width.saturating_sub(2) as usize;
        let scope_width = if show_columns { 9 } else { 0 };
        let key_width = if show_columns {
            let max_key = entries
                .iter()
                .map(|e| crate::kit::text::width(e.key))
                .max()
                .unwrap_or(0);
            if max_key > 0 {
                max_key.max(crate::kit::text::width(t("Key"))).min(18)
            } else {
                0
            }
        } else {
            0
        };
        let label_width =
            content_width.saturating_sub(scope_width + key_width + usize::from(key_width > 0));
        let items: Vec<_> = entries
            .iter()
            .map(|e| {
                let style = if e.unavailable.is_some() {
                    Style::default().fg(crate::kit::theme::FAINT)
                } else {
                    Style::default()
                };
                let mut label = e.label.clone();
                if let Some(reason) = e.unavailable {
                    label = format!("{label} · {}", t(reason));
                }
                let fitted_label = palette_column(&label, label_width);
                let mut row_spans = Vec::new();
                if scope_width > 0 {
                    row_spans.push(Span::styled(
                        palette_column(t(e.scope), scope_width),
                        crate::kit::theme::label(),
                    ));
                }
                row_spans.extend(highlight_query(&fitted_label, &palette.query, style));
                if key_width > 0 {
                    row_spans.push(Span::raw(" "));
                    row_spans.push(Span::styled(
                        palette_column(e.key, key_width),
                        Style::default().fg(crate::kit::theme::FOCUS),
                    ));
                }
                ListItem::new(Line::from(row_spans))
            })
            .collect();
        let empty = items.is_empty();
        if let Some(reason) = entries
            .get(palette.selected)
            .and_then(|entry| entry.unavailable)
        {
            f.render_widget(
                Paragraph::new(palette_column(t(reason), rows[1].width as usize))
                    .style(Style::default().fg(crate::kit::theme::Tone::Warning.color())),
                rows[1],
            );
        } else if show_columns && !empty {
            let mut header = vec![
                Span::raw("  "),
                Span::styled(
                    palette_column(t("Scope"), scope_width),
                    crate::kit::theme::label(),
                ),
                Span::styled(
                    palette_column(t("Command"), label_width),
                    crate::kit::theme::label(),
                ),
            ];
            if key_width > 0 {
                header.push(Span::raw(" "));
                header.push(Span::styled(
                    palette_column(t("Key"), key_width),
                    crate::kit::theme::label(),
                ));
            }
            f.render_widget(Paragraph::new(Line::from(header)), rows[1]);
        }
        let mut state = ListState::default().with_selected(
            (!empty).then_some(palette.selected.min(entries.len().saturating_sub(1))),
        );
        let geometry = crate::kit::SelectableList::render(
            f,
            List::new(items)
                .highlight_style(crate::theme::selected())
                .highlight_symbol(if palette.focus == PaletteFocus::List {
                    "› "
                } else {
                    "  "
                }),
            rows[2],
            rows[2],
            &mut state,
            entries.len(),
            1,
        );
        if empty {
            crate::kit::widgets::empty_state(
                f,
                rows[2],
                t("No matching command"),
                Some(t("Ctrl-U clear")),
            );
        }
        self.hits.borrow_mut().clear();
        self.hits.borrow_mut().bind_rows(&geometry, Target::Palette);
    }
}

/// Highlights every whitespace-separated query token in `text` while keeping total display width intact.
fn highlight_query(text: &str, query: &str, base: Style) -> Vec<Span<'static>> {
    let tokens: Vec<&str> = query.split_whitespace().collect();
    if tokens.is_empty() {
        return vec![Span::styled(text.to_owned(), base)];
    }
    let mut spans = vec![Span::styled(text.to_owned(), base)];
    for token in tokens {
        let mut next = Vec::with_capacity(spans.len());
        for span in spans {
            if span.style == base {
                next.extend(crate::theme::mark_matches(&span.content, token, base));
            } else {
                next.push(span);
            }
        }
        spans = next;
    }
    spans
}

/// Pad terminal columns rather than Unicode scalar count (Chinese scopes are double width).
fn palette_column(text: &str, width: usize) -> String {
    crate::kit::text::fit_column(text, width)
}

#[cfg(test)]
#[path = "../test/ui_shell_palette_layout_test.rs"]
mod palette_layout_tests;
