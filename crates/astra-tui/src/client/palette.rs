//! Shared command palette entries, prefix modes (`> @ # ?`), localized matching, and typed dispatch.
use crate::client::{
    commands,
    editor::Editor,
    i18n::{language, t, translate, Language},
    intents::EditorAction,
    layout::PageId,
    navigation::*,
    preferences::{LanguageChoice, ThemeId},
    protocol::Action,
    state::*,
};
use astra_model::runtime::{Command, Mode};

#[derive(Clone)]
pub enum Intent {
    Page(usize),
    TopPage(PageId),
    SelectGroup(usize),
    SelectNode { group: String, node: String },
    TestSelectedGroup,
    TestAllGroups,
    CloseAllConnections,
    ExplainRoute,
    EditNodes,
    EditRules,
    SplitInlineNodes,
    MigrateSubscriptions,
    AttachNodeFile,
    AddSubscriptionNodeFile,
    DetachNodeFile,
    PrevNodeSource,
    NextNodeSource,
    NewInstance,
    /// Instance operation on the active profile.
    Op(Operation),
    Runtime(Command),
    Activate {
        name: String,
    },
    Connect,
    ForceStart,
    DisconnectDirect,
    ToggleTheme,
    ToggleLanguage,
    OpenHelp,
    NodeExport(bool),
    NodeImport,
    RuleExport,
    RuleImport,
    Validate,
    Registered(commands::Id),
}

pub struct Entry {
    pub scope: &'static str,
    pub label: String,
    pub key: &'static str,
    pub run: Intent,
    pub unavailable: Option<&'static str>,
}

/// Parse optional palette prefix (`>`, `@`, `#`, `?`) per DESIGN.md §2.2.
pub fn parse_prefix(query: &str) -> (Option<char>, &str) {
    let trimmed = query.trim_start();
    if let Some(first) = trimmed.chars().next() {
        if matches!(first, '>' | '@' | '#' | '?') {
            return (Some(first), trimmed[first.len_utf8()..].trim_start());
        }
    }
    (None, trimmed)
}

pub fn filter_and_rank_entries(
    entries: Vec<Entry>,
    english_entries: Vec<Entry>,
    current_language: Language,
    query: &str,
) -> Vec<Entry> {
    let (_, raw) = parse_prefix(query);
    let trimmed = raw.trim().to_lowercase();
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
    pub fn palette_entries_in(&self, language: Language) -> Vec<Entry> {
        self.palette_entries_for_query(language, self.page, "")
    }

    pub fn palette_entries_for_page(&self, language: Language, page: usize) -> Vec<Entry> {
        self.palette_entries_for_query(language, page, "")
    }

    pub fn palette_entries_for_query(
        &self,
        language: Language,
        page: usize,
        query: &str,
    ) -> Vec<Entry> {
        let (prefix, rest) = parse_prefix(query);
        let direct = self.is_direct_core();
        let manager_only = direct.then_some("Requires the manager");
        let mut entries = Vec::new();
        let mut add = |scope: &'static str, label: String, key: &'static str, run, unavailable| {
            entries.push(Entry {
                scope,
                label,
                key,
                run,
                unavailable,
            })
        };

        // 1. Pages (no prefix)
        if prefix.is_none() {
            let visible_main: Vec<PageId> = self
                .visible_pages()
                .into_iter()
                .filter(|&p| p != PageId::Settings)
                .collect();
            for page_id in PageId::ALL {
                let key: &'static str = if page_id == PageId::Settings {
                    ","
                } else {
                    visible_main
                        .iter()
                        .position(|&p| p == page_id)
                        .and_then(|i| ["1", "2", "3", "4", "5", "6", "7", "8", "9"].get(i).copied())
                        .unwrap_or("")
                };
                let unavailable = (direct && !page_id.allowed_in_direct_core())
                    .then_some("Requires the manager");
                add(
                    "Pages",
                    translate(page_id.title_key(), language).into(),
                    key,
                    Intent::TopPage(page_id),
                    unavailable,
                );
            }
        }

        // 2. Actions (no prefix or `>`)
        if prefix.is_none() || prefix == Some('>') {
            let profile = self.active_core();
            let running = profile.is_some_and(|r| r.pid.is_some()) || direct;
            let no_profile = if direct {
                None
            } else {
                profile.is_none().then_some("No profile yet")
            };
            let not_running = if direct {
                None
            } else if profile.is_none() {
                no_profile
            } else {
                (!running).then_some("Not running")
            };
            let live = if self.live().is_some() {
                None
            } else {
                not_running.or(Some("Runtime unavailable"))
            };

            if direct {
                add(
                    "Actions",
                    translate("Disconnect direct core", language).into(),
                    "s",
                    Intent::DisconnectDirect,
                    None,
                );
            } else {
                add(
                    "Actions",
                    translate(
                        if running {
                            "Stop active profile"
                        } else {
                            "Start active profile"
                        },
                        language,
                    )
                    .into(),
                    "s",
                    Intent::Connect,
                    no_profile,
                );
            }
            add(
                "Actions",
                translate("Apply changes (hot reload)", language).into(),
                "l",
                Intent::Op(Operation::Reload),
                manager_only.or(not_running),
            );
            add(
                "Actions",
                translate("Restart", language).into(),
                "R",
                Intent::Op(Operation::Restart),
                manager_only.or(not_running),
            );
            let force_target = if page == PROFILES {
                self.selected()
            } else {
                profile
            };
            if !direct {
                if let Some(row) = force_target.filter(|row| row.pid.is_none()) {
                    add(
                        "Actions",
                        format!(
                            "{} · {}",
                            translate("Force start", language),
                            row.instance.name
                        ),
                        "F",
                        Intent::ForceStart,
                        None,
                    );
                }
            }
            for (label, mode) in [
                ("Mode: rule", Mode::Rule),
                ("Mode: global", Mode::Global),
                ("Mode: direct", Mode::Direct),
            ] {
                add(
                    "Actions",
                    translate(label, language).into(),
                    "m",
                    Intent::Runtime(Command::SetMode(mode)),
                    live,
                );
            }
            if let Some(snapshot) = self.live() {
                add(
                    "Actions",
                    format!(
                        "{}{}",
                        translate("System proxy", language),
                        if snapshot.system_proxy { " ✓" } else { "" }
                    ),
                    "Space",
                    Intent::Runtime(Command::SystemProxy(!snapshot.system_proxy)),
                    None,
                );
                add(
                    "Actions",
                    format!("TUN{}", if snapshot.tun { " ✓" } else { "" }),
                    "",
                    Intent::Runtime(Command::Tun(!snapshot.tun)),
                    None,
                );
                add(
                    "Actions",
                    format!(
                        "{}{}",
                        translate("Allow LAN", language),
                        if snapshot.allow_lan { " ✓" } else { "" }
                    ),
                    "",
                    Intent::Runtime(Command::AllowLan(!snapshot.allow_lan)),
                    None,
                );
            }
            add(
                "Actions",
                translate("Test selected group", language).into(),
                "t",
                Intent::TestSelectedGroup,
                live,
            );
            add(
                "Actions",
                translate("Test all groups", language).into(),
                "T",
                Intent::TestAllGroups,
                live,
            );
            add(
                "Actions",
                translate("Close all connections", language).into(),
                "X",
                Intent::CloseAllConnections,
                live,
            );
            add(
                "Actions",
                translate("Route test", language).into(),
                "r",
                Intent::ExplainRoute,
                not_running,
            );
            add(
                "Actions",
                translate("Update subscriptions", language).into(),
                "U",
                Intent::Op(Operation::UpdateSubscriptions),
                manager_only.or(no_profile),
            );
            add(
                "Actions",
                translate("New client profile", language).into(),
                "n",
                Intent::NewInstance,
                manager_only,
            );
            add(
                "Actions",
                translate("Validate configuration", language).into(),
                "v",
                Intent::Validate,
                manager_only.or(no_profile),
            );
            add(
                "Actions",
                translate("Edit profile", language).into(),
                "e",
                Intent::Op(Operation::Edit),
                manager_only.or(no_profile),
            );
            add(
                "Actions",
                translate("Edit nodes", language).into(),
                "",
                Intent::EditNodes,
                manager_only.or(no_profile),
            );
            add(
                "Actions",
                translate("Edit rules", language).into(),
                "",
                Intent::EditRules,
                manager_only.or(no_profile),
            );
            if self.editor.as_ref().is_some_and(|e| {
                e.scope == crate::client::editor::EditorScope::Config
                    && e.browsing()
                    && e.has_inline_outbounds()
            }) {
                add(
                    "Actions",
                    translate("Split inline outbounds to .nodes.toml", language).into(),
                    "",
                    Intent::SplitInlineNodes,
                    manager_only,
                );
            }
            if self.editor.as_ref().is_some_and(|e| {
                e.scope == crate::client::editor::EditorScope::Config
                    && e.browsing()
                    && e.has_legacy_subscriptions()
            }) {
                add(
                    "Actions",
                    translate("Migrate subscriptions to node files", language).into(),
                    "",
                    Intent::MigrateSubscriptions,
                    manager_only,
                );
            }
            if self.editing_nodes() && self.node_editor.as_ref().is_some_and(Editor::browsing) {
                add(
                    "Actions",
                    translate("Import nodes", language).into(),
                    "Ctrl-I",
                    Intent::NodeImport,
                    manager_only,
                );
                let unavail = self
                    .node_editor
                    .as_ref()
                    .unwrap()
                    .selected_node_tags()
                    .err()
                    .map(|_| "Select a node to export");
                add(
                    "Actions",
                    translate("Export selected nodes (TOML)", language).into(),
                    "Ctrl-E",
                    Intent::NodeExport(false),
                    manager_only.or(unavail),
                );
                add(
                    "Actions",
                    translate("Export selected nodes (share links)", language).into(),
                    "Ctrl-Shift-E",
                    Intent::NodeExport(true),
                    manager_only.or(unavail),
                );
                add(
                    "Actions",
                    translate("Attach or create external node file", language).into(),
                    "a",
                    Intent::AttachNodeFile,
                    manager_only,
                );
                add(
                    "Actions",
                    translate("Add subscription node file", language).into(),
                    "S",
                    Intent::AddSubscriptionNodeFile,
                    manager_only,
                );
            }
            if self.editing_routing() && self.rule_editor.as_ref().is_some_and(Editor::browsing) {
                add(
                    "Actions",
                    translate("Import rules", language).into(),
                    "Ctrl-I",
                    Intent::RuleImport,
                    manager_only,
                );
                let unavail = self
                    .rule_editor
                    .as_ref()
                    .unwrap()
                    .selected_rule_index()
                    .err()
                    .map(|_| "Select a rule to export");
                add(
                    "Actions",
                    translate("Export selected rule", language).into(),
                    "Ctrl-E",
                    Intent::RuleExport,
                    manager_only.or(unavail),
                );
            }
            add(
                "Actions",
                translate("Connect to core socket…", language).into(),
                "",
                Intent::Registered(commands::Id::ConnectDirect),
                None,
            );
            add(
                "Actions",
                translate("Shut down manager and cores…", language).into(),
                "",
                Intent::Registered(commands::Id::Shutdown),
                manager_only,
            );
            add(
                "Settings",
                format!(
                    "{}: {}",
                    translate("Theme", language),
                    translate(
                        if self.preferences.theme == ThemeId::Light {
                            "Dark"
                        } else {
                            "Light"
                        },
                        language
                    )
                ),
                "",
                Intent::ToggleTheme,
                None,
            );
            add(
                "Settings",
                format!(
                    "{}: {}",
                    translate("Language", language),
                    if language == Language::English {
                        "简体中文"
                    } else {
                        "English"
                    }
                ),
                "",
                Intent::ToggleLanguage,
                None,
            );
            for spec in commands::SPECS {
                if matches!(
                    spec.id,
                    commands::Id::Shutdown
                        | commands::Id::ConnectDirect
                        | commands::Id::Restart
                        | commands::Id::CreateCore
                        | commands::Id::Settings
                ) {
                    continue;
                }
                add(
                    "Actions",
                    translate(spec.label, language).into(),
                    spec.key,
                    Intent::Registered(spec.id),
                    self.command_available(spec.id),
                );
            }
        }

        // 3. Profiles (`@` or no prefix)
        if prefix.is_none() || prefix == Some('@') {
            let active_name = self.active_core().map(|r| r.instance.name.as_str());
            for row in &self.rows {
                let marker = if active_name == Some(row.instance.name.as_str()) {
                    "▸ "
                } else {
                    ""
                };
                let state_str = translate(
                    if row.pid.is_some() {
                        "Running"
                    } else {
                        "Stopped"
                    },
                    language,
                );
                add(
                    "Profiles",
                    format!("{marker}{} · {state_str}", row.instance.name),
                    "Enter",
                    Intent::Activate {
                        name: row.instance.name.clone(),
                    },
                    manager_only,
                );
            }
        }

        // 4. Groups & Nodes (`#` or no prefix)
        if prefix.is_none() || prefix == Some('#') {
            if let Some(snapshot) = self.live() {
                for (gi, group) in snapshot.groups.iter().enumerate() {
                    let sel = group.selected.as_deref().unwrap_or("—");
                    add(
                        "Groups",
                        format!("{} › {sel}", group.name),
                        "",
                        Intent::SelectGroup(gi),
                        None,
                    );
                }
                if prefix == Some('#') || !rest.is_empty() {
                    for group in &snapshot.groups {
                        for member in &group.members {
                            let lat = member
                                .delay_ms
                                .map(|ms| format!("  {ms} ms"))
                                .unwrap_or_default();
                            add(
                                "Nodes",
                                format!("{} › {}{lat}", group.name, member.name),
                                "",
                                Intent::SelectNode {
                                    group: group.name.clone(),
                                    node: member.name.clone(),
                                },
                                None,
                            );
                        }
                    }
                }
            }
        }

        // 5. Help topics (`?`)
        if prefix == Some('?') {
            for group in commands::KEYMAP_GROUPS {
                for &(keys, desc) in group.bindings {
                    add(
                        "Help",
                        format!("{} · {}", translate(group.title, language), translate(desc, language)),
                        keys,
                        Intent::OpenHelp,
                        None,
                    );
                }
            }
        }

        entries
    }

    pub fn palette_matches(&self, query: &str) -> Vec<Entry> {
        self.palette_matches_for_page(query, self.page)
    }

    pub fn palette_matches_for_page(&self, query: &str, page: usize) -> Vec<Entry> {
        let current_language = language();
        let entries = self.palette_entries_for_query(current_language, page, query);
        let (_, rest) = parse_prefix(query);
        if rest.trim().is_empty() {
            return entries;
        }
        let english_entries = self.palette_entries_for_query(Language::English, page, query);
        filter_and_rank_entries(entries, english_entries, current_language, query)
    }

    pub fn command_help(&self) -> String {
        commands::help()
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
            Intent::TopPage(page_id) => {
                self.suspend_editor();
                self.navigate_top_page(page_id)
            }
            Intent::SelectGroup(idx) => {
                self.live_state.group_selection = idx;
                self.proxies.subview = crate::client::proxies::ProxiesSubview::Groups;
                self.navigate(PROXIES)
            }
            Intent::SelectNode { group, node } => {
                let prev = self
                    .live()
                    .and_then(|s| s.groups.iter().find(|g| g.name == group))
                    .and_then(|g| g.selected.clone());
                let instance = self.runtime.instance.clone();
                if let Some(previous_member) = prev {
                    self.record_transient_undo(
                        format!("{group} → {node}"),
                        crate::client::undo::InverseRuntimeOp::Select {
                            instance,
                            group: group.clone(),
                            previous_member,
                        },
                    );
                }
                self.runtime_action(Command::Select {
                    group,
                    member: node,
                })
            }
            Intent::TestSelectedGroup => {
                self.navigate(PROXIES);
                self.test_selected_group()
            }
            Intent::TestAllGroups => {
                if let Some(group) = self.live().and_then(|s| s.groups.first()).map(|g| g.name.clone()) {
                    self.runtime_action(Command::TestGroup(group))
                } else {
                    Input::Idle
                }
            }
            Intent::CloseAllConnections => {
                self.navigate(CONNECTIONS);
                self.close_all_connections()
            }
            Intent::ExplainRoute => {
                self.rules.subview = crate::client::rules::RulesSubview::RouteTest;
                self.navigate(RULES)
            }
            Intent::EditNodes => self.edit_nodes(),
            Intent::EditRules => self.edit_rules(),
            Intent::SplitInlineNodes => self.editor_action(EditorAction::SplitInlineNodes),
            Intent::MigrateSubscriptions => self.editor_action(EditorAction::MigrateSubscriptions),
            Intent::AttachNodeFile => self.editor_action(EditorAction::AttachNodeFile),
            Intent::AddSubscriptionNodeFile => {
                self.editor_action(EditorAction::AddSubscriptionNodeFile)
            }
            Intent::DetachNodeFile => self.editor_action(EditorAction::DetachNodeFile),
            Intent::PrevNodeSource => self.editor_action(EditorAction::PrevNodeSource),
            Intent::NextNodeSource => self.editor_action(EditorAction::NextNodeSource),
            Intent::NewInstance => {
                self.navigate(PROFILES);
                self.prompt(Prompt::AddName);
                Input::Idle
            }
            Intent::Op(operation) => self.active_operation(operation),
            Intent::Runtime(command) => self.runtime_action(command),
            Intent::Activate { name } => {
                if let Some(index) = self.rows.iter().position(|r| r.instance.name == name) {
                    self.selected_profile = index;
                    return self.activate_profile(name);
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
            Intent::DisconnectDirect => {
                self.direct_core = None;
                self.runtime.snapshot = None;
                self.message = t("Disconnected from direct core").into();
                Input::Idle
            }
            Intent::ToggleTheme => {
                self.change_preferences(|p| {
                    p.theme = if p.theme == ThemeId::Light {
                        ThemeId::Dark
                    } else {
                        ThemeId::Light
                    };
                });
                Input::Idle
            }
            Intent::ToggleLanguage => {
                let next = if language() == Language::English {
                    LanguageChoice::Simplified
                } else {
                    LanguageChoice::English
                };
                self.change_preferences(|p| {
                    p.language = next;
                });
                Input::Idle
            }
            Intent::OpenHelp => Input::Frontend(commands::Id::Help),
            Intent::NodeExport(share) => self.start_node_export(share),
            Intent::NodeImport => {
                self.prompt(Prompt::ImportNode(crate::client::import::MergeMode::Append));
                Input::Idle
            }
            Intent::RuleExport => self.editor_action(EditorAction::ExportItems { share: false }),
            Intent::RuleImport => self.editor_action(EditorAction::ImportItems { rules: true }),
            Intent::Validate => match self.active_core() {
                Some(row) => Input::Run(Action::Validate(row.instance.name.clone()), None),
                None => Input::Idle,
            },
            Intent::Registered(id) => self.run_command(id),
        }
    }
}

#[cfg(test)]
#[path = "test/palette_test.rs"]
mod tests;
