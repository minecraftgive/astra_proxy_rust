//! Shared command palette entries, localized matching and typed dispatch.
use crate::{
    commands,
    editor::Editor,
    i18n::{language, t, translate, Language},
    intents::EditorAction,
    navigation::*,
    protocol::{Action, Kind},
    state::*,
    update,
};
use astra_model::runtime::{Command, Mode};
#[derive(Clone, Copy, Default)]
pub enum PaletteMode {
    #[default]
    Commands,
    Profiles(Kind),
}
#[derive(Clone)]
pub enum Intent {
    Page(usize),
    TestSelectedGroup,
    CloseAllConnections,
    ExplainRoute,
    EditRules,
    NewInstance,
    /// Instance operation on the active profile.
    Op(Operation),
    Runtime(Command),
    Activate {
        name: String,
        kind: Kind,
    },
    Connect,
    ForceStart,
    NodeExport(bool),
    NodeImport,
    RuleExport,
    RuleImport,
    Validate,
    Update(update::Command),
    /// Opens the package installation overlay (also under Settings → Installation).
    Installation,
    Registered(commands::Id),
}

pub struct Entry {
    pub scope: &'static str,
    pub label: String,
    pub key: &'static str,
    pub run: Intent,
    pub unavailable: Option<&'static str>,
}

impl Entry {
    pub fn requires_editor(&self) -> bool {
        match &self.run {
            Intent::NodeImport
            | Intent::NodeExport(_)
            | Intent::RuleImport
            | Intent::RuleExport => true,
            Intent::Registered(id) => commands::SPECS
                .iter()
                .any(|spec| spec.id == *id && spec.scope == commands::Scope::Editor),
            _ => false,
        }
    }
}
pub fn filter_and_rank_entries(
    entries: Vec<Entry>,
    english_entries: Vec<Entry>,
    current_language: Language,
    query: &str,
) -> Vec<Entry> {
    let trimmed = query.trim().to_lowercase();
    if trimmed.is_empty() {
        return entries;
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    let mut ranked: Vec<(bool, u8, usize, Entry)> = entries
        .into_iter()
        .zip(english_entries)
        .enumerate()
        .filter_map(|(index, (entry, english))| {
            let local_hay = format!(
                "{} {} {}",
                translate(entry.scope, current_language),
                entry.label,
                entry.key
            )
            .to_lowercase();
            let en_hay = format!(
                "{} {} {}",
                translate(english.scope, Language::English),
                english.label,
                english.key
            )
            .to_lowercase();
            if !tokens
                .iter()
                .all(|tok| local_hay.contains(tok) || en_hay.contains(tok))
            {
                return None;
            }
            let local_label = entry.label.to_lowercase();
            let en_label = english.label.to_lowercase();
            let tier = if entry.key.eq_ignore_ascii_case(&trimmed)
                || local_label.starts_with(&trimmed)
                || en_label.starts_with(&trimmed)
            {
                0
            } else if local_label.contains(&trimmed) || en_label.contains(&trimmed) {
                1
            } else {
                2
            };
            Some((entry.unavailable.is_some(), tier, index, entry))
        })
        .collect();
    ranked.sort_by_key(|(unavailable, tier, index, _)| (*unavailable, *tier, *index));
    ranked.into_iter().map(|(_, _, _, entry)| entry).collect()
}

impl Client {
    pub fn palette_matches_for_view(
        &self,
        mode: PaletteMode,
        query: &str,
        page: usize,
        editor_active: bool,
    ) -> Vec<Entry> {
        self.palette_matches_for_page(mode, query, page)
            .into_iter()
            .filter(|entry| editor_active || !entry.requires_editor())
            .collect()
    }
    pub fn run_palette_entry_for_view(
        &mut self,
        entry: Entry,
        page: usize,
        editor_active: bool,
    ) -> Input {
        if entry.requires_editor() && !editor_active {
            return Input::Idle;
        }
        self.page = page;
        if !editor_active && entry.unavailable.is_none() {
            if let Intent::Registered(id) = &entry.run {
                return self.run_page_command(page, *id);
            }
        }
        self.run_palette_entry(entry)
    }

    pub fn palette_entries_in(&self, language: Language, mode: PaletteMode) -> Vec<Entry> {
        self.palette_entries_for_page(language, mode, self.page)
    }
    pub fn palette_entries_for_page(
        &self,
        language: Language,
        mode: PaletteMode,
        page: usize,
    ) -> Vec<Entry> {
        let mut entries = Vec::new();
        let chooser = match mode {
            PaletteMode::Commands => None,
            PaletteMode::Profiles(kind) => Some(kind),
        };
        let kind = chooser.unwrap_or(self.kind);
        let profiles: Vec<_> = self
            .rows
            .iter()
            .filter(|r| r.instance.kind == kind)
            .collect();
        for row in profiles {
            entries.push(Entry {
                scope: match kind {
                    Kind::Core => "Profile",
                    Kind::Server => "Server",
                },
                label: format!(
                    "{} · {}",
                    row.instance.name,
                    translate(
                        if row.pid.is_some() {
                            "Running"
                        } else {
                            "Stopped"
                        },
                        language,
                    )
                ),
                key: if chooser.is_some() { "" } else { "p" },
                run: Intent::Activate {
                    name: row.instance.name.clone(),
                    kind,
                },
                unavailable: None,
            });
        }
        if chooser.is_some() {
            return entries;
        }
        for (index, page) in PAGES.iter().enumerate() {
            entries.push(Entry {
                scope: "Go to",
                label: translate(page, language).into(),
                key: ["1", "2", "3", "4", "5", "6", "7"][index],
                run: Intent::Page(index),
                unavailable: None,
            });
        }
        let profile = self.active_core();
        let running = profile.is_some_and(|r| r.pid.is_some());
        let no_profile = profile.is_none().then_some("No profile yet");
        let not_running = if profile.is_none() {
            no_profile
        } else {
            (!running).then_some("Not running")
        };
        let live = if self.live().is_some() {
            None
        } else {
            not_running.or(Some("Runtime unavailable"))
        };
        let standalone = profile.is_some_and(|row| {
            self.details
                .get(&row.instance.name)
                .is_some_and(|d| d.modes.iter().any(|m| m == "Standalone"))
        });
        let no_explain =
            not_running.or_else(|| standalone.then_some("Standalone mode has no routing rules"));
        let mut add = |scope, label: &str, key, run, unavailable| {
            entries.push(Entry {
                scope,
                label: translate(label, language).into(),
                key,
                run,
                unavailable,
            })
        };
        add(
            "Run",
            if running {
                "Disconnect profile"
            } else {
                "Connect profile"
            },
            "c",
            Intent::Connect,
            no_profile,
        );
        add(
            "Run",
            "Apply changes (hot reload)",
            "r",
            Intent::Op(Operation::Reload),
            not_running,
        );
        add(
            "Run",
            "Full restart",
            "",
            Intent::Op(Operation::Restart),
            not_running,
        );
        let force_target = if page == PROFILES {
            self.selected()
        } else {
            profile
        };
        if let Some(row) =
            force_target.filter(|row| row.pid.is_none() && row.instance.kind != Kind::Server)
        {
            add(
                "Run",
                &format!(
                    "{} · {}",
                    translate("Force start", language),
                    row.instance.name
                ),
                "",
                Intent::ForceStart,
                None,
            );
        }
        for (label, mode) in [
            ("Mode: rule", Mode::Rule),
            ("Mode: global", Mode::Global),
            ("Mode: direct", Mode::Direct),
        ] {
            add(
                "Run",
                label,
                "m",
                Intent::Runtime(Command::SetMode(mode)),
                live,
            );
        }
        if let Some(snapshot) = self.live() {
            add(
                "Takeover",
                "Toggle system proxy",
                "S",
                Intent::Runtime(Command::SystemProxy(!snapshot.system_proxy)),
                None,
            );
            add(
                "Takeover",
                "Toggle TUN (administrator)",
                "T",
                Intent::Runtime(Command::Tun(!snapshot.tun)),
                None,
            );
            add(
                "Takeover",
                "Toggle LAN access",
                "A",
                Intent::Runtime(Command::AllowLan(!snapshot.allow_lan)),
                None,
            );
        } else {
            for (label, key) in [
                ("Toggle system proxy", "S"),
                ("Toggle TUN (administrator)", "T"),
                ("Toggle LAN access", "A"),
            ] {
                add("Takeover", label, key, Intent::Page(OVERVIEW), live);
            }
        }
        add(
            "Takeover",
            "Reset runtime state",
            "",
            Intent::Runtime(Command::Reset),
            live,
        );
        add(
            "Proxies",
            "Test selected group",
            "t",
            Intent::TestSelectedGroup,
            live,
        );
        add(
            "Proxies",
            "Node tests · exit IP",
            "D",
            Intent::Op(Operation::Diagnostics),
            no_profile,
        );
        add(
            "Proxies",
            "Network tools · DNS / TCP / ICMP",
            "N",
            Intent::Op(Operation::NetTools),
            no_profile,
        );
        add(
            "Proxies",
            "Update subscriptions",
            "U",
            Intent::Op(Operation::UpdateSubscriptions),
            no_profile,
        );
        add(
            "Connections",
            "Close all connections",
            "X",
            Intent::CloseAllConnections,
            live,
        );
        add(
            "Rules",
            "Test a route",
            "t",
            Intent::ExplainRoute,
            no_explain,
        );
        add("Rules", "Edit rules", "e", Intent::EditRules, no_profile);
        add(
            "Profile",
            "Edit profile",
            "e",
            Intent::Op(Operation::Edit),
            no_profile,
        );
        add("Profile", "New instance", "n", Intent::NewInstance, None);
        add(
            "Profile",
            "Validate configuration",
            "v",
            Intent::Validate,
            no_profile,
        );
        add(
            "Profile",
            "Configuration path",
            "",
            Intent::Op(Operation::Config),
            no_profile,
        );
        add(
            "Profile",
            "Copy configuration",
            "y",
            Intent::Op(Operation::Copy),
            no_profile,
        );
        add(
            "Profile",
            "Export configuration",
            "E",
            Intent::Op(Operation::ExportConfig),
            no_profile,
        );
        if self.kind == Kind::Core && self.editor.as_ref().is_some_and(Editor::browsing) {
            add("Nodes", "Import nodes", "Ctrl-I", Intent::NodeImport, None);
            let unavailable = self
                .editor
                .as_ref()
                .unwrap()
                .selected_node_tags()
                .err()
                .map(|_| "Select a node to export");
            add(
                "Nodes",
                "Export selected nodes (TOML)",
                "Ctrl-E",
                Intent::NodeExport(false),
                unavailable,
            );
            add(
                "Nodes",
                "Export selected nodes (share links)",
                "Ctrl-Shift-E",
                Intent::NodeExport(true),
                unavailable,
            );
        }
        if self.editing_routing() && self.rule_editor.as_ref().is_some_and(Editor::browsing) {
            add("Rules", "Import rules", "Ctrl-I", Intent::RuleImport, None);
            let unavailable = self
                .rule_editor
                .as_ref()
                .unwrap()
                .selected_rule_index()
                .err()
                .map(|_| "Select a rule to export");
            add(
                "Rules",
                "Export selected rule",
                "Ctrl-E",
                Intent::RuleExport,
                unavailable,
            );
        }
        for command in update::Command::ALL {
            add(
                "Updates",
                command.label(),
                "",
                Intent::Update(command),
                command.unavailable(self.updates.status.as_ref()),
            );
        }
        add(
            "Updates",
            "Install current package",
            "",
            Intent::Installation,
            None,
        );
        for spec in commands::SPECS {
            add(
                "General",
                spec.label,
                spec.key,
                Intent::Registered(spec.id),
                self.command_available(spec.id),
            );
        }
        entries
    }
    pub fn palette_matches(&self, mode: PaletteMode, query: &str) -> Vec<Entry> {
        self.palette_matches_for_page(mode, query, self.page)
    }
    pub fn palette_matches_for_page(
        &self,
        mode: PaletteMode,
        query: &str,
        page: usize,
    ) -> Vec<Entry> {
        let current_language = language();
        let entries = self.palette_entries_for_page(current_language, mode, page);
        if query.trim().is_empty() {
            return entries;
        }
        let english_entries = self.palette_entries_for_page(Language::English, mode, page);
        filter_and_rank_entries(entries, english_entries, current_language, query)
    }
    pub fn command_help(&self) -> String {
        let mut result = commands::help();
        result.push_str("\nPage and profile actions · F2 opens these commands\n");
        for entry in self
            .palette_entries_in(language(), PaletteMode::Commands)
            .into_iter()
            .filter(|entry| entry.scope != "General")
        {
            result.push_str(&format!(
                "{}  {}{}\n",
                entry.key,
                entry.label,
                entry
                    .unavailable
                    .map(|reason| format!(" ({})", t(reason)))
                    .unwrap_or_default()
            ));
        }
        result
    }
    pub fn run_palette_entry(&mut self, entry: Entry) -> Input {
        if let Some(reason) = entry.unavailable {
            self.message = t(reason).into();
            return Input::Idle;
        }
        self.run_intent(entry.run)
    }
    pub fn run_intent(&mut self, intent: Intent) -> Input {
        match intent {
            Intent::Page(page) => {
                self.suspend_editor();
                self.navigate(page)
            }
            Intent::TestSelectedGroup => {
                self.navigate(PROXIES);
                self.test_selected_group()
            }
            Intent::CloseAllConnections => {
                self.navigate(CONNECTIONS);
                self.close_all_connections()
            }
            Intent::ExplainRoute => {
                self.navigate(RULES);
                self.explain_active_route()
            }
            Intent::EditRules => self.edit_rules(),
            Intent::NewInstance => {
                self.navigate(PROFILES);
                self.prompt(Prompt::AddName);
                Input::Idle
            }
            Intent::Op(operation) => self.active_operation(operation),
            Intent::Runtime(command) => self.runtime_action(command),
            Intent::Activate { name, kind } => {
                if let Some(index) = self
                    .rows
                    .iter()
                    .filter(|r| r.instance.kind == kind)
                    .position(|r| r.instance.name == name)
                {
                    if kind == Kind::Core {
                        let input = self.activate_profile(name);
                        if self.page == PROFILES {
                            self.kind = Kind::Core;
                            self.selections[0] = index;
                        }
                        return input;
                    } else {
                        self.navigate(PROFILES);
                        self.kind = kind;
                        self.selections[kind_index(kind)] = index;
                    }
                }
                Input::Idle
            }
            Intent::Connect => self.toggle_active(),
            Intent::ForceStart => {
                if self.page == PROFILES {
                    self.operation(Operation::ForceStart)
                } else {
                    self.active_operation(Operation::ForceStart)
                }
            }
            Intent::NodeExport(share) => self.start_node_export(share),
            Intent::NodeImport => {
                self.prompt(Prompt::ImportNode(crate::import::MergeMode::Append));
                Input::Idle
            }
            Intent::RuleExport => self.editor_action(EditorAction::ExportItems { share: false }),
            Intent::RuleImport => self.editor_action(EditorAction::ImportItems { rules: true }),
            Intent::Validate => match self.active_core() {
                Some(row) => Input::Run(Action::Validate(row.instance.name.clone()), None),
                None => Input::Idle,
            },
            Intent::Update(command) => command.run(self),
            Intent::Installation => {
                self.open_installation();
                Input::Idle
            }
            Intent::Registered(id) => self.run_command(id),
        }
    }
}

#[cfg(test)]
#[path = "test/palette_test.rs"]
mod tests;
