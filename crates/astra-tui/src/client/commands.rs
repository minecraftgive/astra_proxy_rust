//! Shared global command registry driving Help, Command Palette, and key dispatch (DESIGN.md §2.2).
use crate::client::i18n::t;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Id {
    Palette,
    Help,
    CopyTerminal,
    Settings,
    Search,
    NextMatch,
    PreviousMatch,
    Save,
    Tasks,
    Logs,
    Monitor,
    Quit,
    Restart,
    CreateCore,
    Shutdown,
    ConnectDirect,
    Import,
    ExternalEditor,
    ReadExternal,
    Discard,
    OverwriteConflict,
    Undo,
    Redo,
    TransientUndo,
    History,
    Pause,
    MotionFull,
    MotionReduced,
    MotionOff,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Global,
    Editor,
    Live,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Repeat {
    Once,
    Navigation,
}

pub struct Spec {
    pub id: Id,
    pub label: &'static str,
    pub key: &'static str,
    pub scope: Scope,
    pub repeat: Repeat,
}

pub const SPECS: &[Spec] = &[
    Spec {
        id: Id::Palette,
        label: "Command palette",
        key: "Ctrl-K / F2",
        scope: Scope::Global,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::Help,
        label: "Keyboard help",
        key: "F1",
        scope: Scope::Global,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::CopyTerminal,
        label: "Copy terminal proxy commands to clipboard",
        key: "F4",
        scope: Scope::Global,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::Search,
        label: "Find in current view",
        key: "/",
        scope: Scope::Global,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::NextMatch,
        label: "Next match",
        key: "F3",
        scope: Scope::Global,
        repeat: Repeat::Navigation,
    },
    Spec {
        id: Id::PreviousMatch,
        label: "Previous match",
        key: "Shift-F3",
        scope: Scope::Global,
        repeat: Repeat::Navigation,
    },
    Spec {
        id: Id::Save,
        label: "Save and apply draft",
        key: "Ctrl-S",
        scope: Scope::Editor,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::Tasks,
        label: "Tasks drawer",
        key: "F6",
        scope: Scope::Global,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::Logs,
        label: "TUI log",
        key: "F7",
        scope: Scope::Global,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::Monitor,
        label: "Monitor page",
        key: "F9",
        scope: Scope::Global,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::Quit,
        label: "Quit TUI (cores keep running)",
        key: "Ctrl-C / q",
        scope: Scope::Global,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::Restart,
        label: "Restart",
        key: "R",
        scope: Scope::Global,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::CreateCore,
        label: "New client profile",
        key: "",
        scope: Scope::Global,
        repeat: Repeat::Once,
    },
    // DESIGN.md §1.2: Q single-key shutdown removed; palette command only (with confirmation).
    Spec {
        id: Id::Shutdown,
        label: "Shut down manager and cores…",
        key: "",
        scope: Scope::Global,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::ConnectDirect,
        label: "Connect to core socket…",
        key: "",
        scope: Scope::Global,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::Import,
        label: "Import into draft",
        key: "",
        scope: Scope::Editor,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::ExternalEditor,
        label: "Open external editor",
        key: "E",
        scope: Scope::Editor,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::ReadExternal,
        label: "Read external draft",
        key: "",
        scope: Scope::Editor,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::Discard,
        label: "Discard current draft",
        key: "",
        scope: Scope::Editor,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::OverwriteConflict,
        label: "Overwrite disk with current draft",
        key: "",
        scope: Scope::Editor,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::Undo,
        label: "Rollback configuration / undo draft",
        key: "Ctrl-Z",
        scope: Scope::Global,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::Redo,
        label: "Redo draft edit",
        key: "Ctrl-Y",
        scope: Scope::Editor,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::TransientUndo,
        label: "Undo last runtime action",
        key: "u",
        scope: Scope::Live,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::History,
        label: "Configuration history rollback",
        key: "H",
        scope: Scope::Global,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::Pause,
        label: "Pause / resume live display",
        key: "p",
        scope: Scope::Live,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::Settings,
        label: "Open settings",
        key: ",",
        scope: Scope::Global,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::MotionFull,
        label: "Motion: normal",
        key: "",
        scope: Scope::Global,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::MotionReduced,
        label: "Motion: reduced",
        key: "",
        scope: Scope::Global,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::MotionOff,
        label: "Motion: off",
        key: "",
        scope: Scope::Global,
        repeat: Repeat::Once,
    },
];

/// Grouped keymap registry driving the Help overlay and palette `?` mode (DESIGN.md §2.2).
pub struct KeymapGroup {
    pub title: &'static str,
    pub bindings: &'static [(&'static str, &'static str)],
}

pub const KEYMAP_GROUPS: &[KeymapGroup] = &[
    KeymapGroup {
        title: "Navigation",
        bindings: &[
            ("1–9 ,", "Pages · Settings"),
            ("[ ]", "Previous / next segment"),
            ("Tab / S-Tab", "Switch pane focus"),
            ("h j k l / ↑↓", "Move & switch panes"),
            ("gg / G", "Top / bottom"),
            ("PgUp / PgDn", "Scroll page (Ctrl-U / Ctrl-D)"),
        ],
    },
    KeymapGroup {
        title: "Global",
        bindings: &[
            ("Ctrl-K : F2", "Command palette (> @ # ?)"),
            ("? / F1", "Keyboard help"),
            ("/", "Filter / search"),
            ("Esc", "Back / clear"),
            ("Enter / Space", "Primary action / toggle"),
        ],
    },
    KeymapGroup {
        title: "Runtime",
        bindings: &[
            ("m", "Cycle mode Rule → Global → Direct"),
            ("s / R", "Start / stop · restart"),
            ("p", "Switch profile (@) · pause live"),
            ("u", "Undo last runtime action"),
            ("F4", "Copy terminal proxy env"),
        ],
    },
    KeymapGroup {
        title: "Edit",
        bindings: &[
            ("Ctrl-S / Ctrl-Z", "Save draft · undo"),
            ("e / E", "Edit · external editor"),
            ("y", "Copy"),
        ],
    },
    KeymapGroup {
        title: "Panels",
        bindings: &[
            ("F6", "Tasks drawer"),
            ("F7", "TUI log"),
            ("F9", "Monitor page"),
        ],
    },
    KeymapGroup {
        title: "App",
        bindings: &[("q / Ctrl-C", "Quit TUI (cores keep running)")],
    },
];

pub fn shortcut(key: KeyEvent) -> Option<Id> {
    if key.kind == KeyEventKind::Release {
        return None;
    }
    SPECS.iter().find_map(|spec| {
        spec.chords()
            .into_iter()
            .any(|chord| {
                (matches!(chord.code, KeyCode::F(_))
                    || chord.modifiers.contains(KeyModifiers::CONTROL))
                    && chord.modifiers == key.modifiers
                    && chord.code == key.code
            })
            .then_some(spec.id)
    })
}

pub fn repeatable(key: KeyEvent) -> bool {
    shortcut(key).is_some_and(|id| {
        SPECS
            .iter()
            .any(|spec| spec.id == id && spec.repeat == Repeat::Navigation)
    })
}

pub fn help() -> String {
    let mut text = String::new();
    for group in KEYMAP_GROUPS {
        text.push_str(t(group.title));
        text.push('\n');
        for (keys, desc) in group.bindings {
            text.push_str(&format!("  {keys:<16} {}\n", t(desc)));
        }
        text.push('\n');
    }
    text.push_str(t("All other actions are in the command palette (: / Ctrl-K).\n"));
    text
}

impl Spec {
    pub fn chords(&self) -> Vec<KeyEvent> {
        self.key
            .split(" / ")
            .filter_map(|text| {
                let mut modifiers = KeyModifiers::NONE;
                let mut text = text;
                loop {
                    if let Some(rest) = text.strip_prefix("Ctrl-") {
                        modifiers.insert(KeyModifiers::CONTROL);
                        text = rest;
                    } else if let Some(rest) = text.strip_prefix("Shift-") {
                        modifiers.insert(KeyModifiers::SHIFT);
                        text = rest;
                    } else if let Some(rest) = text.strip_prefix("Alt-") {
                        modifiers.insert(KeyModifiers::ALT);
                        text = rest;
                    } else {
                        break;
                    }
                }
                let code = if let Some(number) =
                    text.strip_prefix('F').and_then(|n| n.parse::<u8>().ok())
                {
                    KeyCode::F(number)
                } else if text == "Space" {
                    KeyCode::Char(' ')
                } else {
                    let mut chars = text.chars();
                    let first = chars.next()?;
                    if chars.next().is_some() {
                        return None;
                    }
                    let ch = if modifiers.contains(KeyModifiers::CONTROL)
                        || modifiers.contains(KeyModifiers::ALT)
                    {
                        first.to_ascii_lowercase()
                    } else {
                        first
                    };
                    KeyCode::Char(ch)
                };
                Some(KeyEvent::new(code, modifiers))
            })
            .collect()
    }
}
