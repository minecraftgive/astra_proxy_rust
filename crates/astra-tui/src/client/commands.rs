//! Shared global command descriptions, dispatch, palette and help bindings.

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
    CreateServer,
    Shutdown,
    Import,
    ExternalEditor,
    ReadExternal,
    Discard,
    OverwriteConflict,
    Undo,
    Redo,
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
        label: "Task details",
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
        label: "Performance / memory / network monitor",
        key: "F9",
        scope: Scope::Global,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::Quit,
        label: "Leave interface (cores keep running)",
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
        label: "New core profile",
        key: "",
        scope: Scope::Global,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::CreateServer,
        label: "New server",
        key: "",
        scope: Scope::Global,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::Shutdown,
        label: "Stop all instances and manager",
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
        key: "",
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
        label: "Undo draft edit",
        key: "Ctrl-Z",
        scope: Scope::Editor,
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
        id: Id::Pause,
        label: "Pause / resume live display",
        key: "Space",
        scope: Scope::Live,
        repeat: Repeat::Once,
    },
    Spec {
        id: Id::Settings,
        label: "Open settings",
        key: "9",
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

use crate::client::i18n::t;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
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
    let mut text = String::from(t("Tab / Shift-Tab  Focus region\n↑↓ / hjkl / gg / G / Ctrl-D / Ctrl-U  Navigate & scroll\nEnter  Activate focused item\nEsc  Back; configuration drafts are retained\n1–9  Pages (outside text input)\n:  Command palette\nzc / zo / zM / zR  Fold / expand section in editor\nCtrl-Z / Ctrl-Y  Undo / redo draft\ny / n  Confirm / cancel prompt\n\n"));
    for spec in SPECS.iter().filter(|s| !s.key.is_empty()) {
        text.push_str(&format!("{}  {}\n", spec.key, t(spec.label)));
    }
    text.push_str(&format!(
        "\n{}\n{}\n",
        t("Logs"),
        t(crate::client::logs::KEY_HELP)
    ));
    text.push_str(&format!(
        "\n{}\n{}\n",
        t("Nodes"),
        t("n add node · Enter fold/edit · [ ] source · A attach · S sub · X detach · v/V mark · y duplicate · d delete · K/J move · / search · Ctrl-I import · Ctrl-E export · Ctrl-S save")
    ));
    text.push_str(&format!(
        "\n{}\n{}\n",
        t("Rules"),
        t("n add rule · Enter edit · d delete · K/J move · v/V mark · m move · e toggle rule_set · r rename rule_set · / search · t test route · Ctrl-I import rules · Ctrl-E export rule · Ctrl-S save")
    ));
    text.push_str(t("\nAll other actions are in the command palette.\n"));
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
