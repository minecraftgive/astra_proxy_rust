//! Workspace 6: UI Preferences & Runtime Technical Internals.
use crate::client::preferences::{LanguageChoice, Preferences};
use crate::kit::TextInput;
use crate::v2::{
    action::{KeyOutcome, UiCommand},
    i18n::{tr, tr3, Lang},
    state::AppState,
    theme::{display_width, format_duration, truncate_display, Theme},
};
use astra_model::runtime::Coverage;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
    Frame,
};
use std::sync::atomic::{AtomicUsize, Ordering};

const SHORTCUTS_ZH: &[(&str, &str)] = &[
    ("Tab", "切换栏"),
    ("g", "语言"),
    ("c", "主题"),
    ("e", "编辑终端"),
    ("n", "切终端"),
    ("Ctrl+S", "保存"),
    ("r", "刷新"),
];

const SHORTCUTS_EN: &[(&str, &str)] = &[
    ("Tab", "Pane"),
    ("g", "Lang"),
    ("c", "Theme"),
    ("e", "Edit term"),
    ("n", "Cycle term"),
    ("Ctrl+S", "Save"),
    ("r", "Refresh"),
];

const SHORTCUTS_EDIT_ZH: &[(&str, &str)] = &[
    ("Enter/Esc", "完成输入"),
    ("Ctrl+S", "保存偏好"),
];

const SHORTCUTS_EDIT_EN: &[(&str, &str)] = &[
    ("Enter/Esc", "Done"),
    ("Ctrl+S", "Save"),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FocusPane {
    #[default]
    Preferences,
    Internals,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PrefField {
    #[default]
    Language,
    Theme,
    Terminal,
    Actions,
}

impl PrefField {
    const ALL: [Self; 4] = [Self::Language, Self::Theme, Self::Terminal, Self::Actions];

    fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&f| f == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    fn prev(self) -> Self {
        let idx = Self::ALL.iter().position(|&f| f == self).unwrap_or(0);
        Self::ALL[(idx + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

#[derive(Default)]
pub struct State {
    pub focus: FocusPane,
    pub selected_pref: PrefField,
    pub selected_action: usize,
    pub editing_terminal: bool,
    pub terminal_input: TextInput,
    pub internals_scroll: usize,
    pub internals_viewport_height: AtomicUsize,
}

impl State {
    pub fn sync_from_preferences(&mut self, prefs: &Preferences) {
        if !self.editing_terminal {
            let val = if prefs.terminal.trim().is_empty() {
                "auto".to_owned()
            } else {
                prefs.terminal.clone()
            };
            self.terminal_input = TextInput::new(val);
        }
    }
}

#[derive(Clone, Debug)]
enum HitAction {
    FocusPane(FocusPane),
    SelectPref(PrefField),
    SetLang(Lang),
    SetThemeMono(bool),
    CycleTerminal(isize),
    SetTerminal(String),
    EditTerminal,
    SavePreferences,
    RefreshSystemInfo,
}

#[derive(Clone, Debug)]
struct Hitbox {
    rect: Rect,
    action: HitAction,
}

pub fn captures_text_input(app: &AppState) -> bool {
    app.settings.editing_terminal
}

pub fn paste_text(app: &mut AppState, text: &str) {
    if app.settings.editing_terminal {
        app.settings.terminal_input.insert(text);
    }
}

pub fn shortcuts(app: &AppState) -> &'static [(&'static str, &'static str)] {
    match (app.lang, app.settings.editing_terminal) {
        (Lang::En, true) => SHORTCUTS_EDIT_EN,
        (_, true) => SHORTCUTS_EDIT_ZH,
        (Lang::En, false) => SHORTCUTS_EN,
        (_, false) => SHORTCUTS_ZH,
    }
}

pub fn render(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    let _ = render_with_hitboxes(app, Some(frame), area);
}

pub fn handle_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    if app.settings.editing_terminal {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('s') {
            app.settings.editing_terminal = false;
            save_preferences(app);
            return KeyOutcome::Handled;
        }
        match key.code {
            KeyCode::Enter | KeyCode::Esc => {
                app.settings.editing_terminal = false;
                return KeyOutcome::Handled;
            }
            _ => {
                app.settings.terminal_input.key(key);
                return KeyOutcome::Handled;
            }
        }
    }

    if key.modifiers.contains(KeyModifiers::CONTROL) {
        match key.code {
            KeyCode::Char('s') => {
                save_preferences(app);
                return KeyOutcome::Handled;
            }
            KeyCode::Char('r') => {
                app.send(UiCommand::LoadSystemInfo);
                return KeyOutcome::Handled;
            }
            _ => {}
        }
    }

    match key.code {
        KeyCode::Tab | KeyCode::BackTab => {
            app.settings.focus = match app.settings.focus {
                FocusPane::Preferences => FocusPane::Internals,
                FocusPane::Internals => FocusPane::Preferences,
            };
            KeyOutcome::Handled
        }
        KeyCode::Char('g') => {
            app.toggle_lang();
            KeyOutcome::Handled
        }
        KeyCode::Char('c') => {
            app.toggle_theme();
            KeyOutcome::Handled
        }
        KeyCode::Char('n') => {
            cycle_terminal(app, 1);
            KeyOutcome::Handled
        }
        KeyCode::Char('e') => {
            app.settings.focus = FocusPane::Preferences;
            app.settings.selected_pref = PrefField::Terminal;
            app.settings.editing_terminal = true;
            KeyOutcome::Handled
        }
        KeyCode::Char('r') | KeyCode::F(5) => {
            app.send(UiCommand::LoadSystemInfo);
            KeyOutcome::Handled
        }
        KeyCode::Up | KeyCode::Char('k') => {
            match app.settings.focus {
                FocusPane::Preferences => {
                    app.settings.selected_pref = app.settings.selected_pref.prev();
                }
                FocusPane::Internals => {
                    app.settings.internals_scroll =
                        app.settings.internals_scroll.saturating_sub(1);
                }
            }
            KeyOutcome::Handled
        }
        KeyCode::Down | KeyCode::Char('j') => {
            match app.settings.focus {
                FocusPane::Preferences => {
                    app.settings.selected_pref = app.settings.selected_pref.next();
                }
                FocusPane::Internals => {
                    let max_scroll = max_internals_scroll(app);
                    app.settings.internals_scroll =
                        app.settings.internals_scroll.saturating_add(1).min(max_scroll);
                }
            }
            KeyOutcome::Handled
        }
        KeyCode::PageUp => {
            if app.settings.focus == FocusPane::Internals {
                let step = page_step(app);
                app.settings.internals_scroll =
                    app.settings.internals_scroll.saturating_sub(step);
                KeyOutcome::Handled
            } else {
                KeyOutcome::Ignored
            }
        }
        KeyCode::PageDown => {
            if app.settings.focus == FocusPane::Internals {
                let step = page_step(app);
                let max_scroll = max_internals_scroll(app);
                app.settings.internals_scroll = app
                    .settings
                    .internals_scroll
                    .saturating_add(step)
                    .min(max_scroll);
                KeyOutcome::Handled
            } else {
                KeyOutcome::Ignored
            }
        }
        KeyCode::Home => {
            if app.settings.focus == FocusPane::Internals {
                app.settings.internals_scroll = 0;
                KeyOutcome::Handled
            } else {
                KeyOutcome::Ignored
            }
        }
        KeyCode::End => {
            if app.settings.focus == FocusPane::Internals {
                app.settings.internals_scroll = max_internals_scroll(app);
                KeyOutcome::Handled
            } else {
                KeyOutcome::Ignored
            }
        }
        KeyCode::Left | KeyCode::Right if app.settings.focus == FocusPane::Preferences => {
            let dir = if key.code == KeyCode::Right { 1 } else { -1 };
            activate_pref_field(app, dir, false);
            KeyOutcome::Handled
        }
        KeyCode::Enter | KeyCode::Char(' ') if app.settings.focus == FocusPane::Preferences => {
            activate_pref_field(app, 1, true);
            KeyOutcome::Handled
        }
        _ => KeyOutcome::Ignored,
    }
}

pub fn handle_mouse(app: &mut AppState, mouse: MouseEvent, area: Rect) -> bool {
    let layout = split_layout(area);
    match mouse.kind {
        MouseEventKind::ScrollUp => {
            if rect_contains(layout.internals, mouse.column, mouse.row) {
                app.settings.focus = FocusPane::Internals;
                app.settings.internals_scroll = app.settings.internals_scroll.saturating_sub(3);
                return true;
            }
            false
        }
        MouseEventKind::ScrollDown => {
            if rect_contains(layout.internals, mouse.column, mouse.row) {
                app.settings.focus = FocusPane::Internals;
                let max_scroll = max_internals_scroll(app);
                app.settings.internals_scroll =
                    app.settings.internals_scroll.saturating_add(3).min(max_scroll);
                return true;
            }
            false
        }
        MouseEventKind::Down(MouseButton::Left) => {
            let hitboxes = render_with_hitboxes(app, None, area);
            if let Some(hit) = hitboxes
                .iter()
                .rev()
                .find(|h| rect_contains(h.rect, mouse.column, mouse.row))
            {
                apply_hit_action(app, &hit.action);
                return true;
            }
            false
        }
        _ => false,
    }
}

fn apply_hit_action(app: &mut AppState, action: &HitAction) {
    match action {
        HitAction::FocusPane(pane) => {
            app.settings.focus = *pane;
            if *pane != FocusPane::Preferences {
                app.settings.editing_terminal = false;
            }
        }
        HitAction::SelectPref(field) => {
            app.settings.focus = FocusPane::Preferences;
            app.settings.selected_pref = *field;
            if *field != PrefField::Terminal {
                app.settings.editing_terminal = false;
            }
        }
        HitAction::SetLang(lang) => {
            app.settings.focus = FocusPane::Preferences;
            app.settings.selected_pref = PrefField::Language;
            app.settings.editing_terminal = false;
            app.set_lang(*lang);
        }
        HitAction::SetThemeMono(mono) => {
            app.settings.focus = FocusPane::Preferences;
            app.settings.selected_pref = PrefField::Theme;
            app.settings.editing_terminal = false;
            if app.theme.is_mono() != *mono {
                app.toggle_theme();
            }
        }
        HitAction::CycleTerminal(dir) => {
            app.settings.focus = FocusPane::Preferences;
            app.settings.selected_pref = PrefField::Terminal;
            app.settings.editing_terminal = false;
            cycle_terminal(app, *dir);
        }
        HitAction::SetTerminal(id) => {
            app.settings.focus = FocusPane::Preferences;
            app.settings.selected_pref = PrefField::Terminal;
            app.settings.editing_terminal = false;
            app.settings.terminal_input = TextInput::new(id.clone());
        }
        HitAction::EditTerminal => {
            app.settings.focus = FocusPane::Preferences;
            app.settings.selected_pref = PrefField::Terminal;
            app.settings.editing_terminal = true;
        }
        HitAction::SavePreferences => {
            app.settings.focus = FocusPane::Preferences;
            app.settings.selected_pref = PrefField::Actions;
            app.settings.selected_action = 0;
            app.settings.editing_terminal = false;
            save_preferences(app);
        }
        HitAction::RefreshSystemInfo => {
            app.settings.focus = FocusPane::Preferences;
            app.settings.selected_pref = PrefField::Actions;
            app.settings.selected_action = 1;
            app.settings.editing_terminal = false;
            app.send(UiCommand::LoadSystemInfo);
        }
    }
}

fn activate_pref_field(app: &mut AppState, dir: isize, trigger_primary: bool) {
    match app.settings.selected_pref {
        PrefField::Language => {
            if dir >= 0 {
                app.toggle_lang();
            } else {
                let prev = match app.lang {
                    Lang::ZhCn => Lang::ZhTw,
                    Lang::ZhTw => Lang::En,
                    Lang::En => Lang::ZhCn,
                };
                app.set_lang(prev);
            }
        }
        PrefField::Theme => app.toggle_theme(),
        PrefField::Terminal => {
            if trigger_primary {
                app.settings.editing_terminal = true;
            } else {
                cycle_terminal(app, dir);
            }
        }
        PrefField::Actions => {
            if trigger_primary {
                if app.settings.selected_action == 0 {
                    save_preferences(app);
                } else {
                    app.send(UiCommand::LoadSystemInfo);
                }
            } else {
                app.settings.selected_action = 1usize.saturating_sub(app.settings.selected_action);
            }
        }
    }
}

fn save_preferences(app: &mut AppState) {
    let raw = app.settings.terminal_input.text.trim();
    let terminal = if raw.is_empty() {
        "auto".to_owned()
    } else {
        raw.to_owned()
    };
    app.settings.terminal_input = TextInput::new(terminal.clone());
    app.send(UiCommand::SaveUiPreferences {
        language: app.lang.to_choice(),
        terminal,
    });
}

fn terminal_choices(app: &AppState) -> Vec<(String, String)> {
    let mut choices = vec![("auto".to_owned(), "auto".to_owned())];
    if let Some(info) = &app.system_info {
        for cand in &info.terminals {
            if !cand.id.eq_ignore_ascii_case("auto")
                && !choices.iter().any(|(id, _)| id == &cand.id)
            {
                choices.push((cand.id.clone(), cand.label.clone()));
            }
        }
    }
    choices
}

fn cycle_terminal(app: &mut AppState, dir: isize) {
    let choices = terminal_choices(app);
    if choices.is_empty() {
        return;
    }
    let current = current_terminal_value(app);
    let idx = choices
        .iter()
        .position(|(id, _)| id == &current)
        .unwrap_or(0);
    let len = choices.len() as isize;
    let next_idx = ((idx as isize + dir).rem_euclid(len)) as usize;
    app.settings.terminal_input = TextInput::new(choices[next_idx].0.clone());
}

fn current_terminal_value(app: &AppState) -> String {
    let raw = app.settings.terminal_input.text.trim();
    if raw.is_empty() {
        if app.preferences.terminal.trim().is_empty() {
            "auto".to_owned()
        } else {
            app.preferences.terminal.clone()
        }
    } else {
        raw.to_owned()
    }
}

fn preferences_dirty(app: &AppState) -> bool {
    let saved_term = if app.preferences.terminal.trim().is_empty() {
        "auto"
    } else {
        app.preferences.terminal.trim()
    };
    let cur_term = current_terminal_value(app);
    let lang_changed = app.preferences.language != LanguageChoice::System
        && app.preferences.language != app.lang.to_choice();
    cur_term != saved_term || lang_changed
}

struct SettingsLayout {
    prefs: Rect,
    internals: Rect,
}

fn split_layout(area: Rect) -> SettingsLayout {
    if area.width >= 96 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(44), Constraint::Percentage(56)])
            .split(area);
        SettingsLayout {
            prefs: cols[0],
            internals: cols[1],
        }
    } else {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
            .split(area);
        SettingsLayout {
            prefs: rows[0],
            internals: rows[1],
        }
    }
}

fn rect_contains(rect: Rect, col: u16, row: u16) -> bool {
    col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

fn page_step(app: &AppState) -> usize {
    app.settings
        .internals_viewport_height
        .load(Ordering::Relaxed)
        .saturating_sub(2)
        .max(4)
}

fn max_internals_scroll(app: &AppState) -> usize {
    let total = build_internals_lines(app).len();
    let vp = app
        .settings
        .internals_viewport_height
        .load(Ordering::Relaxed)
        .max(4);
    total.saturating_sub(vp)
}

fn render_with_hitboxes(app: &AppState, mut frame: Option<&mut Frame<'_>>, area: Rect) -> Vec<Hitbox> {
    let layout = split_layout(area);
    let mut hitboxes = Vec::new();
    hitboxes.push(Hitbox {
        rect: layout.prefs,
        action: HitAction::FocusPane(FocusPane::Preferences),
    });
    hitboxes.push(Hitbox {
        rect: layout.internals,
        action: HitAction::FocusPane(FocusPane::Internals),
    });

    render_preferences_pane(app, frame.as_deref_mut(), layout.prefs, &mut hitboxes);
    render_internals_pane(app, frame, layout.internals);
    hitboxes
}

fn render_preferences_pane(
    app: &AppState,
    frame: Option<&mut Frame<'_>>,
    area: Rect,
    hitboxes: &mut Vec<Hitbox>,
) {
    let t = &app.theme;
    let l = app.lang;
    let focused = app.settings.focus == FocusPane::Preferences;
    let dirty = preferences_dirty(app);
    let title = format!(
        " {}{} ",
        tr(l, "偏好设置", "Preferences"),
        if dirty { " *" } else { "" }
    );
    let block = t.panel_block(title, focused);
    let inner = block.inner(area);

    if inner.width == 0 || inner.height == 0 {
        if let Some(f) = frame {
            f.render_widget(block, area);
        }
        return;
    }

    let max_cols = inner.width as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut row_y = inner.y;

    let push_pill = |spans: &mut Vec<Span<'static>>,
                     x: &mut u16,
                     y: u16,
                     text: String,
                     style: Style,
                     action: Option<HitAction>,
                     hitboxes: &mut Vec<Hitbox>| {
        let w = display_width(&text) as u16;
        if let Some(act) = action {
            hitboxes.push(Hitbox {
                rect: Rect::new(*x, y, w, 1),
                action: act,
            });
        }
        *x = x.saturating_add(w);
        spans.push(Span::styled(text, style));
    };

    // Row 0: Language
    {
        let active_row = focused && app.settings.selected_pref == PrefField::Language;
        let marker = if active_row { "▸ " } else { "  " };
        let label = format!("{marker}{}: ", tr(l, "语言", "Language"));
        let mut x = inner.x.saturating_add(display_width(&label) as u16);
        let mut spans = vec![Span::styled(
            label,
            if active_row { t.accent_style() } else { t.muted_style() },
        )];
        hitboxes.push(Hitbox {
            rect: Rect::new(inner.x, row_y, inner.width, 1),
            action: HitAction::SelectPref(PrefField::Language),
        });
        for (lang_opt, pill_label) in [
            (Lang::ZhCn, " 简中 "),
            (Lang::ZhTw, " 繁中 "),
            (Lang::En, " EN "),
        ] {
            push_pill(
                &mut spans,
                &mut x,
                row_y,
                pill_label.to_owned(),
                t.pill_style(app.lang == lang_opt),
                Some(HitAction::SetLang(lang_opt)),
                hitboxes,
            );
            push_pill(
                &mut spans,
                &mut x,
                row_y,
                " ".to_owned(),
                t.surface_style(),
                None,
                hitboxes,
            );
        }
        lines.push(Line::from(spans));
        row_y = row_y.saturating_add(1);
    }

    lines.push(Line::raw(""));
    row_y = row_y.saturating_add(1);

    // Row 1: Theme
    {
        let active_row = focused && app.settings.selected_pref == PrefField::Theme;
        let marker = if active_row { "▸ " } else { "  " };
        let label = format!("{marker}{}: ", tr(l, "主题", "Theme"));
        let mut x = inner.x.saturating_add(display_width(&label) as u16);
        let mut spans = vec![Span::styled(
            label,
            if active_row { t.accent_style() } else { t.muted_style() },
        )];
        hitboxes.push(Hitbox {
            rect: Rect::new(inner.x, row_y, inner.width, 1),
            action: HitAction::SelectPref(PrefField::Theme),
        });
        for (is_mono, pill_label) in [(false, " Dark "), (true, " Mono ")] {
            push_pill(
                &mut spans,
                &mut x,
                row_y,
                pill_label.to_owned(),
                t.pill_style(app.theme.is_mono() == is_mono),
                Some(HitAction::SetThemeMono(is_mono)),
                hitboxes,
            );
            push_pill(
                &mut spans,
                &mut x,
                row_y,
                " ".to_owned(),
                t.surface_style(),
                None,
                hitboxes,
            );
        }
        lines.push(Line::from(spans));
        row_y = row_y.saturating_add(1);
    }

    lines.push(Line::raw(""));
    row_y = row_y.saturating_add(1);

    // Row 2: Preferred Terminal (input + cycle + detected pills)
    {
        let active_row = focused && app.settings.selected_pref == PrefField::Terminal;
        let editing = app.settings.editing_terminal;
        let marker = if active_row { "▸ " } else { "  " };
        let label = format!("{marker}{}: ", tr(l, "终端", "Terminal"));
        let mut x = inner.x.saturating_add(display_width(&label) as u16);
        let mut spans = vec![Span::styled(
            label,
            if active_row { t.accent_style() } else { t.muted_style() },
        )];
        hitboxes.push(Hitbox {
            rect: Rect::new(inner.x, row_y, inner.width, 1),
            action: HitAction::SelectPref(PrefField::Terminal),
        });
        push_pill(
            &mut spans,
            &mut x,
            row_y,
            " < ".to_owned(),
            t.pill_style(false),
            Some(HitAction::CycleTerminal(-1)),
            hitboxes,
        );
        push_pill(
            &mut spans,
            &mut x,
            row_y,
            " ".to_owned(),
            t.surface_style(),
            None,
            hitboxes,
        );
        let cur = current_terminal_value(app);
        let cursor = if editing { "_" } else { "" };
        let box_width = max_cols.saturating_sub(26).clamp(10, 26);
        let input_txt = format!(" {}{} ", truncate_display(&cur, box_width), cursor);
        let input_style = if editing {
            t.selection_style()
        } else if active_row {
            t.pill_style(true)
        } else {
            t.surface_alt_style()
        };
        push_pill(
            &mut spans,
            &mut x,
            row_y,
            input_txt,
            input_style,
            Some(HitAction::EditTerminal),
            hitboxes,
        );
        push_pill(
            &mut spans,
            &mut x,
            row_y,
            " ".to_owned(),
            t.surface_style(),
            None,
            hitboxes,
        );
        push_pill(
            &mut spans,
            &mut x,
            row_y,
            " > ".to_owned(),
            t.pill_style(false),
            Some(HitAction::CycleTerminal(1)),
            hitboxes,
        );
        lines.push(Line::from(spans));
        row_y = row_y.saturating_add(1);

        // Candidate pills line
        let mut c_x = inner.x.saturating_add(4);
        let mut c_spans = vec![Span::raw("    ")];
        for (id, _lbl) in terminal_choices(app) {
            let tag = format!(" {id} ");
            if (c_x as usize + display_width(&tag)) >= (inner.x as usize + max_cols) {
                break;
            }
            push_pill(
                &mut c_spans,
                &mut c_x,
                row_y,
                tag,
                t.pill_style(cur == id),
                Some(HitAction::SetTerminal(id)),
                hitboxes,
            );
            push_pill(
                &mut c_spans,
                &mut c_x,
                row_y,
                " ".to_owned(),
                t.surface_style(),
                None,
                hitboxes,
            );
        }
        lines.push(Line::from(c_spans));
        row_y = row_y.saturating_add(1);
    }

    lines.push(Line::raw(""));
    row_y = row_y.saturating_add(1);

    // Row 3: Save & Refresh Actions
    {
        let active_row = focused && app.settings.selected_pref == PrefField::Actions;
        let marker = if active_row { "▸ " } else { "  " };
        let mut x = inner.x.saturating_add(2);
        let mut spans = vec![Span::styled(
            marker,
            if active_row { t.accent_style() } else { t.muted_style() },
        )];
        hitboxes.push(Hitbox {
            rect: Rect::new(inner.x, row_y, inner.width, 1),
            action: HitAction::SelectPref(PrefField::Actions),
        });
        let save_active = active_row && app.settings.selected_action == 0;
        let save_txt = if dirty {
            format!(" Ctrl+S {} * ", tr(l, "保存偏好", "Save"))
        } else {
            format!(" Ctrl+S {} ", tr(l, "保存偏好", "Save"))
        };
        push_pill(
            &mut spans,
            &mut x,
            row_y,
            save_txt,
            t.pill_style(save_active || dirty),
            Some(HitAction::SavePreferences),
            hitboxes,
        );
        push_pill(
            &mut spans,
            &mut x,
            row_y,
            "  ".to_owned(),
            t.surface_style(),
            None,
            hitboxes,
        );
        let refresh_active = active_row && app.settings.selected_action == 1;
        let refresh_txt = format!(" r {} ", tr(l, "刷新系统信息", "Refresh info"));
        push_pill(
            &mut spans,
            &mut x,
            row_y,
            refresh_txt,
            t.pill_style(refresh_active),
            Some(HitAction::RefreshSystemInfo),
            hitboxes,
        );
        lines.push(Line::from(spans));
    }

    lines.push(Line::raw(""));

    // Preference file & Silent / Auto-start note
    lines.push(Line::styled(
        format!("  ── {} ──", tr(l, "启动与文件", "Startup & File")),
        t.accent_style(),
    ));
    let (startup_on, silent_on) = platform_startup_flags(&app.preferences);
    lines.push(Line::from(vec![
        Span::styled(
            format!("  {}: ", tr(l, "开机自启", "Auto-start")),
            t.muted_style(),
        ),
        Span::styled(
            yes_no(l, startup_on),
            if startup_on { t.success_style() } else { t.text_style() },
        ),
        Span::styled("  │  ", t.muted_style()),
        Span::styled(
            format!("{}: ", tr(l, "静默启动", "Silent")),
            t.muted_style(),
        ),
        Span::styled(
            yes_no(l, silent_on),
            if silent_on { t.info_style() } else { t.text_style() },
        ),
    ]));
    lines.push(Line::styled(
        format!(
            "  {}",
            truncate_display(
                tr3(
                    l,
                    "说明: 启用静默启动 (--silent) 时不主动弹出前端窗口，偏好保存在 ui-preferences.json。",
                    "說明: 啟用靜默啟動 (--silent) 時不主動彈出前端視窗，偏好儲存在 ui-preferences.json。",
                    "Note: --silent starts without opening a window; saved to ui-preferences.json.",
                ),
                max_cols.saturating_sub(2),
            )
        ),
        t.muted_style(),
    ));
    let pref_path = app
        .preferences_path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| crate::client::preferences::FILE.to_owned());
    lines.push(kv_line(
        t,
        tr(l, "配置文件", "Prefs file"),
        &pref_path,
        max_cols,
    ));
    if let Some(err) = &app.preferences_error {
        lines.push(Line::styled(
            format!("  ! {}", truncate_display(err, max_cols.saturating_sub(4))),
            t.warning_style(),
        ));
    }

    if let Some(f) = frame {
        f.render_widget(
            Paragraph::new(lines).block(block).wrap(Wrap { trim: false }),
            area,
        );
    }
}

fn render_internals_pane(app: &AppState, frame: Option<&mut Frame<'_>>, area: Rect) {
    let t = &app.theme;
    let l = app.lang;
    let focused = app.settings.focus == FocusPane::Internals;
    let title = format!(
        " {} ",
        tr(l, "运行时与技术信息", "Runtime & Internals")
    );
    let block = t.panel_block(title, focused);
    let inner = block.inner(area);

    if inner.width == 0 || inner.height == 0 {
        if let Some(f) = frame {
            f.render_widget(block, area);
        }
        return;
    }

    app.settings
        .internals_viewport_height
        .store(inner.height as usize, Ordering::Relaxed);

    let all_lines = build_internals_lines(app);
    let vp = inner.height as usize;
    let max_scroll = all_lines.len().saturating_sub(vp);
    let scroll = app.settings.internals_scroll.min(max_scroll);
    let visible: Vec<Line<'static>> = all_lines.into_iter().skip(scroll).take(vp).collect();

    if let Some(f) = frame {
        f.render_widget(Paragraph::new(visible).block(block), area);
    }
}

fn build_internals_lines(app: &AppState) -> Vec<Line<'static>> {
    let t = &app.theme;
    let l = app.lang;
    let mut lines: Vec<Line<'static>> = Vec::new();
    let max_cols = 96usize;

    // Section 1: Active Instance, PID, boot_id & Generations
    lines.push(Line::styled(
        format!("  ── {} ──", tr(l, "实例与代数", "Instance & Generations")),
        t.accent_style(),
    ));

    let inst_name = app.active_instance_name().unwrap_or("-");
    let kind_str = match app.active_kind() {
        Some(astra_model::CoreKind::Core) => "Core",
        Some(astra_model::CoreKind::Server) => "Server",
        None => "-",
    };
    let status_txt = if let Some(row) = app.active_instance_ref() {
        if row.pid.is_some() {
            format!(
                "{} · {}",
                tr(l, "● 实时", "● LIVE"),
                format_duration(row.uptime)
            )
        } else {
            tr(l, "○ 已停止", "○ Stopped").to_owned()
        }
    } else {
        "-".to_owned()
    };
    lines.push(kv_line(
        t,
        tr(l, "当前实例", "Instance"),
        &format!("{inst_name} ({kind_str})  {status_txt}"),
        max_cols,
    ));

    let pid_str = app
        .active_instance_ref()
        .and_then(|r| r.pid)
        .map(|p| p.to_string())
        .unwrap_or_else(|| "-".to_owned());
    let boot_str = app.active_boot_id().unwrap_or("-");
    lines.push(kv_line(t, "PID", &pid_str, max_cols));
    lines.push(kv_line(t, "boot_id", boot_str, max_cols));

    if let Some(tel) = app.telemetry() {
        let active_gen = match tel.active_generation {
            Some(g) => format_generation_label(l, g),
            None => "-".to_owned(),
        };
        let cov = coverage_label(tel.coverage);
        lines.push(kv_line(
            t,
            tr(l, "热重载代", "Generation"),
            &active_gen,
            max_cols,
        ));
        lines.push(kv_line(
            t,
            tr(l, "遥测采样", "Telemetry"),
            &format!(
                "seq {} · age {} ms · {} · ingress_paused={}",
                tel.sample_sequence, tel.sample_age_ms, cov, tel.ingress_paused
            ),
            max_cols,
        ));

        if !tel.generations.is_empty() {
            let gen_list: Vec<String> = tel
                .generations
                .iter()
                .map(|g| {
                    let mark = if Some(g.generation) == tel.active_generation {
                        "●"
                    } else {
                        "○"
                    };
                    let lbl = format_generation_label(l, g.generation);
                    let hp = if g.healthy {
                        tr(l, "健康", "ok")
                    } else {
                        tr(l, "异常", "unhealthy")
                    };
                    let age = g
                        .sample_age_ms
                        .map(|ms| format!(" {ms}ms"))
                        .unwrap_or_default();
                    format!("{mark}{lbl}({hp}{age})")
                })
                .collect();
            lines.push(kv_line(
                t,
                tr(l, "代列表", "Generations"),
                &gen_list.join("  "),
                max_cols,
            ));
        }
    } else {
        lines.push(kv_line(
            t,
            tr(l, "热重载代", "Generation"),
            tr(l, "暂无遥测数据", "No runtime telemetry"),
            max_cols,
        ));
    }

    let core_rev = app
        .loaded_doc
        .as_ref()
        .map(|d| format!("{} ({})", d.revision, d.path.display()))
        .unwrap_or_else(|| "-".to_owned());
    let routing_rev = app
        .routing_doc
        .as_ref()
        .map(|d| format!("{} ({})", d.revision, d.path.display()))
        .unwrap_or_else(|| "-".to_owned());
    lines.push(kv_line(
        t,
        tr(l, "Core 文档", "Core doc"),
        &core_rev,
        max_cols,
    ));
    lines.push(kv_line(
        t,
        tr(l, "Routing 文档", "Routing doc"),
        &routing_rev,
        max_cols,
    ));

    lines.push(Line::raw(""));

    // Section 2: Protocol & Build
    lines.push(Line::styled(
        format!("  ── {} ──", tr(l, "协议与构建", "Protocol & Build")),
        t.accent_style(),
    ));
    lines.push(kv_line(
        t,
        tr(l, "IPC 版本", "IPC API"),
        &format!(
            "control v{} · management v{}",
            astra_ipc::control::API_VERSION,
            astra_ipc::management::v2::VERSION
        ),
        max_cols,
    ));

    match &app.system_info {
        None => {
            lines.push(Line::styled(
                format!("  {}", tr(l, "正在加载系统信息...", "Loading system info...")),
                t.muted_style(),
            ));
        }
        Some(sys) => {
            if let Some(info) = &sys.local_info {
                lines.push(kv_line(
                    t,
                    tr(l, "UI 构建", "UI build"),
                    &format_program_summary(info),
                    max_cols,
                ));
                lines.push(kv_line(
                    t,
                    tr(l, "UI 进程", "UI process"),
                    &format!(
                        "PID {} · {} {} · {}",
                        info.system.process_id,
                        info.system.os,
                        info.system.architecture,
                        info.system.ipc_transport
                    ),
                    max_cols,
                ));
            }
            if let Some(mgr) = &sys.manager_info {
                lines.push(kv_line(
                    t,
                    tr(l, "Manager", "Manager"),
                    &format_program_summary(mgr),
                    max_cols,
                ));
                lines.push(kv_line(
                    t,
                    tr(l, "Manager PID", "Manager PID"),
                    &format!(
                        "PID {} · elevated={}",
                        mgr.system.process_id,
                        mgr.system
                            .elevated
                            .map(|b| b.to_string())
                            .unwrap_or_else(|| "-".to_owned())
                    ),
                    max_cols,
                ));
            }
            if let Some(err) = &sys.error {
                lines.push(Line::styled(
                    format!("  ! {}", truncate_display(err, max_cols)),
                    t.warning_style(),
                ));
            }
        }
    }

    lines.push(Line::raw(""));

    // Section 3: Storage & Context Paths
    lines.push(Line::styled(
        format!("  ── {} ──", tr(l, "路径信息", "Paths")),
        t.accent_style(),
    ));
    lines.push(kv_line(
        t,
        "Endpoint",
        &app.endpoint.display().to_string(),
        max_cols,
    ));
    lines.push(kv_line(
        t,
        "Home",
        &app.context.home.display().to_string(),
        max_cols,
    ));
    lines.push(kv_line(
        t,
        "Config dir",
        &app.context.config.display().to_string(),
        max_cols,
    ));
    lines.push(kv_line(
        t,
        "Bin dir",
        &app.context.bin.display().to_string(),
        max_cols,
    ));
    if let Some(paths) = app
        .system_info
        .as_ref()
        .and_then(|s| s.storage_paths.as_ref())
    {
        lines.push(kv_line(
            t,
            tr(l, "Manager 配置", "Mgr config"),
            &paths.config.display().to_string(),
            max_cols,
        ));
        lines.push(kv_line(
            t,
            tr(l, "Manager 状态", "Mgr state"),
            &paths.state.display().to_string(),
            max_cols,
        ));
    }

    lines.push(Line::raw(""));

    // Section 4: Reference Notes (Mode / Takeover / Reload)
    lines.push(Line::styled(
        format!("  ── {} ──", tr(l, "机制说明", "Reference Notes")),
        t.accent_style(),
    ));
    for note in [
        tr3(
            l,
            "• 代理模式 (m): Rule 按规则分流；Global 强制走代理；Direct 全部直连。",
            "• 代理模式 (m): Rule 依規則分流；Global 強制走代理；Direct 全部直連。",
            "• Mode (m): Rule evaluates rules; Global forces proxy; Direct bypasses.",
        ),
        tr3(
            l,
            "• 接管开关 (s/t/l): Sys 写入系统代理；TUN 接管系统网卡流量；LAN 允许局域网设备。",
            "• 接管開關 (s/t/l): Sys 寫入系統代理；TUN 接管系統網卡流量；LAN 允許區域網路裝置。",
            "• Takeover (s/t/l): Sys sets OS proxy; TUN captures NIC traffic; LAN shares ports.",
        ),
        tr3(
            l,
            "• 热重载 (Reload): 启动新一代 Worker 接管新连接，旧连接留在旧代平滑排空后再退出。",
            "• 熱重載 (Reload): 啟動新一代 Worker 接管新連線，舊連線留在舊代平滑排空後再退出。",
            "• Reload: spawns a new worker generation for new flows while prior generations drain.",
        ),
    ] {
        lines.push(Line::styled(
            format!("  {}", truncate_display(note, max_cols)),
            t.muted_style(),
        ));
    }

    lines
}

fn format_generation_label(lang: Lang, gen: u64) -> String {
    match lang {
        Lang::ZhCn | Lang::ZhTw => format!("第 {gen} 代"),
        Lang::En => format!("Gen #{gen}"),
    }
}

fn coverage_label(cov: Coverage) -> &'static str {
    match cov {
        Coverage::Unknown => "Unknown",
        Coverage::Complete => "Complete",
        Coverage::Partial => "Partial",
        Coverage::Stale => "Stale",
    }
}

fn format_program_summary(info: &astra_ipc::management::v2::ProgramInfo) -> String {
    let rev = info
        .build
        .git_revision
        .as_deref()
        .map(|r| {
            let short: String = r.chars().take(8).collect();
            format!(" ({short})")
        })
        .unwrap_or_default();
    format!(
        "{} v{} [{}]{} · {}",
        info.build.name, info.build.version, info.build.profile, rev, info.build.target
    )
}

fn kv_line(t: &Theme, key: &str, value: &str, max_cols: usize) -> Line<'static> {
    let prefix = format!("  {key}: ");
    let rem = max_cols.saturating_sub(display_width(&prefix));
    Line::from(vec![
        Span::styled(prefix, t.muted_style()),
        Span::styled(truncate_display(value, rem.max(12)), t.text_style()),
    ])
}

fn yes_no(lang: Lang, value: bool) -> &'static str {
    if value {
        tr(lang, "已启用", "Enabled")
    } else {
        tr(lang, "未启用", "Off")
    }
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn platform_startup_flags(prefs: &Preferences) -> (bool, bool) {
    (prefs.startup_enabled, prefs.silent_startup)
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn platform_startup_flags(_prefs: &Preferences) -> (bool, bool) {
    (false, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::protocol::{Instance, Row};
    use crate::v2::action::SystemInfoSnapshot;
    use astra_ipc::management::v2::{ProgramInfo, StoragePaths};
    use astra_platform::program_info::{BuildInfo, SystemInfo};
    use astra_model::runtime::{GenerationTelemetry, RuntimeTelemetry, RuntimeView, Snapshot};
    use astra_model::CoreKind;
    use ratatui::{backend::TestBackend, Terminal};
    use std::path::PathBuf;
    use tokio::sync::mpsc;

    fn make_app() -> (AppState, mpsc::Receiver<UiCommand>) {
        let (tx, rx) = mpsc::channel(32);
        let ctx = crate::windows::Context {
            executable: PathBuf::from("astra-tui"),
            home: PathBuf::from("/tmp/astra-home"),
            config: PathBuf::from("/tmp/astra-cfg"),
            bin: PathBuf::from("/tmp/astra-bin"),
            language: crate::i18n::Language::Simplified,
        };
        let mut launch = crate::windows::Launch::default();
        launch.view = Some(crate::windows::View::Settings);
        let mut app = AppState::new(PathBuf::from("/tmp/astra.sock"), ctx, launch, tx);
        app.lang = Lang::ZhCn;
        (app, rx)
    }

    fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            let mut x = 0;
            while x < buf.area.width {
                let sym = buf[(x, y)].symbol();
                out.push_str(sym);
                let step = display_width(sym).max(1) as u16;
                x = x.saturating_add(step);
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn settings_renders_generation_pid_boot_id_and_preferences() {
        let (mut app, _rx) = make_app();
        app.instances = vec![Row {
            instance: Instance {
                name: "proxy".into(),
                kind: CoreKind::Core,
                config: PathBuf::from("proxy.toml"),
            },
            pid: Some(4321),
            state: "Running".into(),
            uptime: 125,
            changed: false,
        }];
        app.active_instance = Some("proxy".into());
        app.runtime = Some(RuntimeView {
            snapshot: Snapshot::default(),
            telemetry: Some(RuntimeTelemetry {
                host_boot_id: "boot-xyz-99".into(),
                active_generation: Some(4),
                sample_sequence: 77,
                sample_age_ms: 18,
                coverage: Coverage::Complete,
                generations: vec![
                    GenerationTelemetry {
                        generation: 3,
                        sample_age_ms: Some(420),
                        healthy: true,
                    },
                    GenerationTelemetry {
                        generation: 4,
                        sample_age_ms: Some(12),
                        healthy: true,
                    },
                ],
                ..Default::default()
            }),
        });
        app.system_info = Some(SystemInfoSnapshot {
            storage_paths: Some(StoragePaths {
                config: PathBuf::from("/var/cfg"),
                state: PathBuf::from("/var/state"),
            }),
            manager_info: Some(ProgramInfo {
                build: BuildInfo {
                    name: "astra-manager".into(),
                    version: "0.2.0".into(),
                    compiled_at: "2026-01-01T00:00:00Z".into(),
                    target: "x86_64-pc-windows-msvc".into(),
                    profile: "release".into(),
                    rustc: "rustc 1.85".into(),
                    git_revision: Some("abcdef1234".into()),
                    debug_assertions: false,
                },
                system: SystemInfo {
                    os: "windows".into(),
                    os_version: Some("11".into()),
                    architecture: "x86_64".into(),
                    family: "windows".into(),
                    logical_cpus: Some(16),
                    process_id: 9000,
                    elevated: Some(false),
                    executable: None,
                    ipc_transport: "named_pipe".into(),
                },
                features: vec![],
                platform_features: vec![],
            }),
            local_info: None,
            terminals: vec![crate::client::terminals::Candidate {
                id: "windows-terminal".into(),
                label: "Windows Terminal".into(),
                executable: None,
            }],
            error: None,
        });

        let mut term = Terminal::new(TestBackend::new(120, 32)).unwrap();
        term.draw(|f| render(&app, f, f.area())).unwrap();
        let text = buffer_text(&term);

        assert!(text.contains("偏好设置"));
        assert!(text.contains("第 4 代"));
        assert!(text.contains("第 3 代"));
        assert!(text.contains("4321"));
        assert!(text.contains("boot-xyz-99"));
        assert!(text.contains("windows-terminal"));
        assert!(text.contains("control v6"));
    }

    #[test]
    fn settings_ctrl_s_emits_save_ui_preferences() {
        let (mut app, mut rx) = make_app();
        app.settings.editing_terminal = true;
        app.settings.terminal_input = TextInput::new("wezterm".into());

        let outcome = handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
        );
        assert_eq!(outcome, KeyOutcome::Handled);
        assert!(!app.settings.editing_terminal);

        match rx.try_recv().unwrap() {
            UiCommand::SaveUiPreferences { language, terminal } => {
                assert_eq!(language, LanguageChoice::Simplified);
                assert_eq!(terminal, "wezterm");
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn settings_n_cycles_discovered_terminals() {
        let (mut app, _rx) = make_app();
        app.system_info = Some(SystemInfoSnapshot {
            terminals: vec![crate::client::terminals::Candidate {
                id: "wezterm".into(),
                label: "WezTerm".into(),
                executable: None,
            }],
            ..Default::default()
        });
        assert_eq!(current_terminal_value(&app), "auto");
        handle_key(&mut app, KeyEvent::from(KeyCode::Char('n')));
        assert_eq!(app.settings.terminal_input.text, "wezterm");
        handle_key(&mut app, KeyEvent::from(KeyCode::Char('n')));
        assert_eq!(app.settings.terminal_input.text, "auto");
    }
}
