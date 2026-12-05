//! Entry-oriented configuration forms. TOML stays an implementation detail of saving.
use crate::app::edit::*;
use crate::app::i18n::{t, tr};
use anyhow::{bail, Context, Result};
use astra_model::CoreKind;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
#[cfg(test)]
use toml_edit::ArrayOfTables;
use toml_edit::{value, DocumentMut, Item, Table, TableLike};

use astra_model::document::{DocumentPath as Path, PathPart as Part};
#[derive(Default, Clone)]
pub struct Form {
    pub path: Path,
    pub selected: usize,
    pub stack: Vec<(Path, usize)>,
    pub mode: Mode,
    pub expanded_nodes: Vec<usize>,
    pub flat: bool,
    pub rename_rule_set: Option<String>,
    pub expanded_rule_sets: Vec<String>,
    pub expanded_collections: Vec<String>,
    pub expanded_rule_groups: Vec<usize>,
    pub expanded_proxy_groups: Vec<String>,
    pub rename_proxy_group: Option<String>,
    /// Entry whose placeholder fields are being filled one after another.
    pub guide: Option<Path>,
    pub last_search: String,
    pub marked_rules: Vec<usize>,
    /// Tags identify the chosen nodes even while unrelated rows fold or expand.
    pub marked_nodes: Vec<String>,
    pub vim_g: bool,
    pub vim_z: bool,
}
#[derive(Default, Clone)]
pub enum Mode {
    #[default]
    Browse,
    Field {
        key: String,
        input: TextInput,
        reveal: bool,
        error: Option<String>,
    },
    Header(TextInput),
    NewOutbound(usize),
    Members {
        options: Vec<String>,
        chosen: Vec<String>,
        cursor: usize,
        /// `/` query while typing; Enter or Esc keeps the cursor on the match.
        find: Option<String>,
    },
    Delete {
        key: Option<String>,
        index: Option<usize>,
    },
    Search(TextInput),
}
use crate::kit::TextInput;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditorScope {
    #[default]
    Config,
    Nodes,
    Routing,
}

#[derive(Clone, Copy)]
enum RuleMove {
    Up,
    Down,
    /// Insert immediately before this original index (len denotes the end).
    Before(usize),
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Choice {
    pub value: String,
    pub label: String,
}

#[derive(Default, Clone)]
pub struct Editor {
    pub interfaces: Vec<String>,
    pub lines: Vec<String>,
    pub row: usize,
    pub col: usize,
    pub original: String,
    /// Parsed comparison baseline; the raw original is kept for conflict detection.
    pub(crate) saved_document: Option<std::sync::Arc<DocumentMut>>,
    // Remember a failed load rather than retrying the converter on every render.
    pub(crate) migration_error: Option<String>,
    /// Uncommitted source input is part of the draft, including invalid TOML.
    pub source_buffer: Option<String>,
    pub name: String,
    pub kind: Option<CoreKind>,
    pub scope: EditorScope,
    pub form: Form,
    pub node_tags: Vec<String>,
    pub other_node_tags: Vec<String>,
    pub source_path: Option<std::path::PathBuf>,
    pub new_file: bool,
    pub read_only: bool,
    pub subscription_nodes: std::collections::BTreeMap<String, astra_model::SubscriptionNodes>,
    pub history: Vec<String>,
    pub future: Vec<String>,
    pub notice: Option<String>,
    pub banner_error: Option<String>,
}
pub const HISTORY_LIMIT: usize = 200;

fn remember(history: &mut Vec<String>, future: &mut Vec<String>, previous: String, limit: usize) {
    history.push(previous);
    if history.len() > limit {
        history.drain(..history.len() - limit);
    }
    future.clear();
}

// Template values of a new entry; guided filling stops on each of them.
pub const PLACEHOLDERS: &[&str] = &[
    "node.example.com",
    "node.example.com:443",
    "127.0.0.1:7890",
    "change-me",
    "00000000-0000-0000-0000-000000000001",
    "example.com",
];

use crate::app::schema::{Row, Spec, Type, OUTBOUND_KINDS};
#[derive(Clone)]
pub enum FlatRow {
    UpdateSubscriptions,
    MigrateSubscriptions,
    SplitInlineNodes,
    Info {
        path: Path,
        label: String,
    },
    Field {
        path: Path,
        spec: Spec,
    },
    Collection {
        path: Path,
        label: String,
    },
    Node {
        index: usize,
        label: String,
    },
    Rule {
        index: usize,
        label: String,
    },
    RuleGroup {
        start: usize,
        end: usize,
        label: String,
    },
    Section {
        path: Path,
        label: String,
    },
    AddHeader {
        path: Path,
    },
}
impl FlatRow {
    pub fn path(&self) -> Path {
        match self {
            Self::UpdateSubscriptions | Self::MigrateSubscriptions => {
                vec![Part::Key("subscriptions".into())]
            }
            Self::SplitInlineNodes => vec![Part::Key("outbounds".into())],
            Self::Info { path, .. }
            | Self::Field { path, .. }
            | Self::Collection { path, .. }
            | Self::Section { path, .. }
            | Self::AddHeader { path } => path.clone(),
            Self::Node { index, .. } => vec![Part::Key("outbounds".into()), Part::Index(*index)],
            Self::Rule { index, .. } => vec![Part::Key("rules".into()), Part::Index(*index)],
            Self::RuleGroup { .. } => vec![Part::Key("rules".into())],
        }
    }
    pub fn node(&self) -> Option<usize> {
        node_index(&self.path())
    }
}
pub(super) fn collection_path(kind: &str) -> Vec<Part> {
    vec![Part::Key(kind.into())]
}
pub fn expanded_proxy_groups(
    doc: &DocumentMut,
    snapshots: &std::collections::BTreeMap<String, astra_model::SubscriptionNodes>,
) -> Result<std::collections::BTreeMap<String, astra_model::groups::Group>> {
    expanded_proxy_groups_with_tags(doc, snapshots, &[])
}
pub fn expanded_proxy_groups_with_tags(
    doc: &DocumentMut,
    snapshots: &std::collections::BTreeMap<String, astra_model::SubscriptionNodes>,
    extra_tags: &[String],
) -> Result<std::collections::BTreeMap<String, astra_model::groups::Group>> {
    let value: toml::Value = toml::from_str(&doc.to_string())?;
    let mut groups: std::collections::BTreeMap<String, astra_model::groups::Group> = value
        .get("proxy_groups")
        .cloned()
        .map(|g| g.try_into())
        .transpose()?
        .unwrap_or_default();
    let mut nodes: std::collections::HashSet<String> = doc
        .get("outbounds")
        .and_then(Item::as_array_of_tables)
        .into_iter()
        .flat_map(|a| a.iter())
        .filter_map(|n| n.get("tag").and_then(Item::as_str))
        .map(str::to_owned)
        .collect();
    for tag in extra_tags {
        if !astra_model::groups::reserved(tag) && !groups.contains_key(tag) {
            nodes.insert(tag.clone());
        }
    }
    for group in groups.values_mut() {
        let Some(source) = &group.subscription else {
            continue;
        };
        let settings = value.get("subscriptions").and_then(|v| v.get(source));
        if let Some(snapshot) = snapshots.get(source).filter(|snapshot| {
            settings
                .and_then(|v| v.get("url"))
                .and_then(toml::Value::as_str)
                == Some(snapshot.url.as_str())
        }) {
            group.members = snapshot.tags.clone();
            nodes.extend(snapshot.tags.iter().cloned());
        }
    }
    astra_model::groups::ensure_default(&mut groups, &nodes).map_err(anyhow::Error::msg)?;
    astra_model::groups::expand(&groups, &nodes).map_err(anyhow::Error::msg)
}
pub fn rule_set_summary(doc: &DocumentMut, path: &[Part]) -> String {
    let Some(table) = table_at(doc.as_table(), path) else {
        return String::new();
    };
    let enabled = table.get("enabled").and_then(Item::as_bool).unwrap_or(true);
    let behavior = table
        .get("behavior")
        .and_then(Item::as_str)
        .unwrap_or("classical");
    let format = table.get("format").and_then(Item::as_str).unwrap_or("yaml");
    let source = if table.get("url").and_then(Item::as_str).is_some() {
        "HTTP".into()
    } else if let Some(path) = table.get("path").and_then(Item::as_str) {
        std::path::Path::new(path)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    } else {
        tr!(
            "inline · {} entries",
            table
                .get("payload")
                .and_then(Item::as_array)
                .map(|v| v.len())
                .unwrap_or(0)
        )
    };
    tr!(
        " · {} · {} · {} · {} references",
        if enabled { t("Enabled") } else { t("Disabled") },
        format!("{behavior}/{format}"),
        source,
        rule_set_references(doc, rule_set_name(path))
    )
}
fn format_adapter_display(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    match astra_platform::egress_os::friendly_interface_name(trimmed) {
        Some(friendly) if !friendly.is_empty() && !friendly.eq_ignore_ascii_case(trimmed) => {
            format!("{friendly} ({trimmed})")
        }
        _ => trimmed.to_owned(),
    }
}

fn push_adapter_choices(
    choices: &mut Vec<Choice>,
    adapters: &[astra_platform::client_os::network_interfaces::AdapterInfo],
    extra: &[String],
    zh: bool,
) {
    for adapter in adapters {
        choices.push(Choice {
            value: adapter.id.clone(),
            label: adapter.display_label(zh),
        });
    }
    for name in extra {
        if !name.is_empty() && !choices.iter().any(|c| c.value == *name) {
            choices.push(Choice {
                value: name.clone(),
                label: format_adapter_display(name),
            });
        }
    }
}

impl Editor {
    pub fn rename_rule_set(&mut self, previous: &str, name: &str) -> Result<()> {
        anyhow::ensure!(
            !name.trim().is_empty() && name.len() <= 128 && !name.chars().any(char::is_control),
            t("请输入规则集名称")
        );
        let mut doc = self.document()?;
        let sets = doc
            .get_mut("rule_sets")
            .and_then(Item::as_table_like_mut)
            .context(t("规则集"))?;
        anyhow::ensure!(
            previous == name || sets.get(name).is_none(),
            t("规则集名称已存在")
        );
        let item = sets.remove(previous).context(t("规则集"))?;
        sets.insert(name, item);
        if let Some(rules) = doc.get_mut("rules").and_then(Item::as_array_of_tables_mut) {
            for rule in rules.iter_mut() {
                if rule.get("kind").and_then(Item::as_str) == Some("rule_set")
                    && rule.get("value").and_then(Item::as_str) == Some(previous)
                {
                    rule["value"] = value(name);
                }
            }
        }
        self.update(doc);
        self.form.expanded_rule_sets.retain(|key| key != previous);
        self.form.path = vec![Part::Key("rule_sets".into()), Part::Key(name.into())];
        let doc = self.document()?;
        self.focus_field(&doc, &self.form.path.clone(), "enabled");
        Ok(())
    }
    pub fn set_subscription_nodes(
        &mut self,
        nodes: std::collections::BTreeMap<String, astra_model::SubscriptionNodes>,
    ) {
        self.subscription_nodes = nodes;
    }
    pub fn requests_subscription_update(&self, key: KeyEvent) -> bool {
        let allowed = match self.scope {
            EditorScope::Config => self.document().is_ok_and(|doc| self.is_core(&doc)),
            EditorScope::Nodes => self
                .document()
                .is_ok_and(|doc| doc.get("subscription").is_some()),
            EditorScope::Routing => false,
        };
        allowed
            && self.browsing()
            && ((key.code == KeyCode::Char('r') && key.modifiers.contains(KeyModifiers::CONTROL))
                || (key.code == KeyCode::Enter
                    && self
                        .document()
                        .ok()
                        .and_then(|doc| {
                            self.visible_rows(&doc)
                                .get(self.form.selected)
                                .map(|row| matches!(row, FlatRow::UpdateSubscriptions))
                        })
                        .unwrap_or(false)))
    }
    pub fn has_legacy_subscriptions(&self) -> bool {
        self.scope == EditorScope::Config
            && self.document().is_ok_and(|doc| {
                doc.get("subscriptions")
                    .and_then(Item::as_table_like)
                    .is_some_and(|t| !t.is_empty())
            })
    }
    pub fn requests_migrate_subscriptions(&self, key: KeyEvent) -> bool {
        self.scope == EditorScope::Config
            && self.browsing()
            && key.code == KeyCode::Enter
            && self
                .document()
                .ok()
                .and_then(|doc| {
                    self.visible_rows(&doc)
                        .get(self.form.selected)
                        .map(|row| matches!(row, FlatRow::MigrateSubscriptions))
                })
                .unwrap_or(false)
    }
    pub fn has_inline_outbounds(&self) -> bool {
        self.scope == EditorScope::Config
            && self.document().is_ok_and(|doc| {
                doc.get("outbounds").is_some_and(|item| {
                    item.as_array_of_tables().is_some_and(|a| !a.is_empty())
                        || item.as_array().is_some_and(|a| !a.is_empty())
                })
            })
    }
    pub fn requests_split_inline_nodes(&self, key: KeyEvent) -> bool {
        self.scope == EditorScope::Config
            && self.browsing()
            && key.code == KeyCode::Enter
            && self
                .document()
                .ok()
                .and_then(|doc| {
                    self.visible_rows(&doc)
                        .get(self.form.selected)
                        .map(|row| matches!(row, FlatRow::SplitInlineNodes))
                })
                .unwrap_or(false)
    }
    pub fn split_inline_nodes_texts(
        core_text: &str,
        existing_nodes_text: Option<&str>,
    ) -> Result<(String, String)> {
        let split = astra_convert::split_nodes_from_core(core_text)?;
        anyhow::ensure!(split.extracted > 0, t("No inline outbounds to split"));
        let nodes_toml = match existing_nodes_text.map(str::trim).filter(|s| !s.is_empty()) {
            Some(existing) => {
                crate::app::import::append_nodes_to_text(&split.nodes_toml, existing)?.text
            }
            None => split.nodes_toml,
        };
        Ok((split.core_toml, nodes_toml))
    }
    pub fn split_inline_nodes(&self, existing_nodes_text: Option<&str>) -> Result<(String, String)> {
        Self::split_inline_nodes_texts(&self.text(), existing_nodes_text)
    }
    pub fn reference_label(&self, doc: &DocumentMut, key: &str, tag: &str) -> String {
        if key == "interface" && proxy_group_name(&self.form.path).is_some() && tag.is_empty() {
            return t("继承全局出口（默认）").to_owned();
        }
        if tag.is_empty() {
            return t("(未设置)").to_owned();
        }
        if key == "selected" {
            if let Some(root) = proxy_group_name(&self.form.path) {
                let extra = self.known_node_tags();
                if let Ok(groups) =
                    expanded_proxy_groups_with_tags(doc, &self.subscription_nodes, &extra)
                {
                    if let Some(path) = astra_model::groups::member_path(&groups, root, tag) {
                        return path.join(" › ");
                    }
                }
            }
        }
        tag.to_owned()
    }
    pub fn display_field_value(&self, path: &[Part], key: &str, raw: &str) -> String {
        let trimmed = raw.trim();
        if last_key(path) == Some("egress") && key == "interface" {
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
                return t("自动识别").to_owned();
            }
            if trimmed.eq_ignore_ascii_case("system") {
                return t("跟随系统路由").to_owned();
            }
            return format_adapter_display(trimmed);
        }
        if proxy_group_name(path).is_some() && key == "interface" {
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("inherit") {
                return t("继承全局出口").to_owned();
            }
            if trimmed.eq_ignore_ascii_case("auto") {
                return t("自动识别").to_owned();
            }
            if trimmed.eq_ignore_ascii_case("system") {
                return t("跟随系统路由").to_owned();
            }
            return format_adapter_display(trimmed);
        }
        if matches!(path, [Part::Key(root), Part::Key(_)] if root == "process_bindings")
            && key == "name"
        {
            return format_adapter_display(trimmed);
        }
        if last_key(path) == Some("egress") && matches!(key, "gateway" | "gateway6") {
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
                return t("自动识别").to_owned();
            }
            if trimmed.eq_ignore_ascii_case("none") {
                return t("无网关（直连链路）").to_owned();
            }
            return trimmed.to_owned();
        }
        raw.to_owned()
    }
    #[cfg(test)]
    pub fn subscription_page(&self) -> bool {
        self.document()
            .ok()
            .and_then(|doc| self.visible_rows(&doc).get(self.form.selected).map(FlatRow::path))
            .is_some_and(|path| matches!(path.first(), Some(Part::Key(key)) if key == "subscriptions"))
    }
    pub fn set_node_tags(&mut self, tags: Vec<String>) {
        self.node_tags = tags;
    }
    pub fn set_other_node_tags(&mut self, tags: Vec<String>) {
        self.other_node_tags = tags;
    }
    pub fn with_new_file(mut self, new_file: bool) -> Self {
        self.new_file = new_file;
        self
    }
    pub fn with_source_path(mut self, path: Option<std::path::PathBuf>) -> Self {
        self.source_path = path;
        self
    }
    pub fn with_read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }
    pub fn original_for_save(&self) -> Option<String> {
        (!self.new_file).then(|| self.original.clone())
    }
    pub(crate) fn known_node_tags(&self) -> Vec<String> {
        let mut tags = self.node_tags.clone();
        for tag in &self.other_node_tags {
            if !tags.contains(tag) {
                tags.push(tag.clone());
            }
        }
        tags
    }
    fn merged_proxy_targets(&self, doc: &DocumentMut) -> Vec<String> {
        let mut values = proxy_targets(doc);
        for tag in self.known_node_tags() {
            if !astra_model::groups::reserved(&tag) && !values.contains(&tag) {
                values.push(tag);
            }
        }
        values.sort();
        values.dedup();
        values
    }
    pub fn reference_values(&self, doc: &DocumentMut, key: &str) -> Option<Vec<String>> {
        self.reference_values_at(doc, &self.form.path, key)
    }
    pub fn reference_values_at(
        &self,
        doc: &DocumentMut,
        path: &[Part],
        key: &str,
    ) -> Option<Vec<String>> {
        if (key == "interface"
            && (last_key(path) == Some("egress") || proxy_group_name(path).is_some()))
            || (matches!(path, [Part::Key(root), Part::Key(_)] if root == "process_bindings")
                && key == "name")
            || (last_key(path) == Some("egress") && matches!(key, "gateway" | "gateway6"))
        {
            return self
                .field_choices_at(doc, path, key, &TextInput::new(String::new()))
                .map(|choices| choices.into_iter().map(|c| c.value).collect());
        }
        if key == "tag"
            && matches!(path, [Part::Key(root), Part::Key(_)] if root == "process_bindings")
        {
            return Some(self.merged_proxy_targets(doc));
        }
        if key == "proxy"
            && (matches!(path, [Part::Key(root), Part::Key(_)] if root == "subscriptions")
                || path == [Part::Key("subscription".into())])
        {
            let mut values = vec!["PROXY".into(), "DIRECT".into()];
            for target in self.merged_proxy_targets(doc) {
                if !values.contains(&target) {
                    values.push(target);
                }
            }
            return Some(values);
        }
        if matches!(key, "dialer_proxy" | "dialer-proxy") {
            let own = table_at(doc.as_table(), path)
                .and_then(|node| node.get("tag"))
                .and_then(Item::as_str);
            let mut values = vec![String::new()];
            values.extend(
                self.merged_proxy_targets(doc)
                    .into_iter()
                    .filter(|name| Some(name.as_str()) != own),
            );
            return Some(values);
        }
        if key == "selected" && proxy_group_name(path).is_some() {
            let extra = self.known_node_tags();
            if let Ok(groups) =
                expanded_proxy_groups_with_tags(doc, &self.subscription_nodes, &extra)
            {
                if groups.contains_key(proxy_group_name(path).unwrap()) {
                    return Some(astra_model::groups::member_choices(
                        &groups,
                        proxy_group_name(path).unwrap(),
                    ));
                }
            }
            return Some(
                table_at(doc.as_table(), path)
                    .and_then(|g| g.get("members"))
                    .and_then(Item::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|m| m.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default(),
            );
        }
        if (key == "default_action" && self.scope == EditorScope::Routing && path.is_empty())
            || (key == "action" && last_key(path) == Some("rules"))
        {
            let mut values = vec!["direct".into(), "block".into()];
            let tags: std::collections::BTreeSet<_> =
                self.node_tags.iter().map(String::as_str).collect();
            if tags.contains("PROXY") {
                values.push("proxy:PROXY".into());
            }
            values.extend(
                tags.into_iter()
                    .filter(|tag| !astra_model::groups::reserved(tag))
                    .map(|tag| format!("proxy:{tag}")),
            );
            return Some(values);
        }
        if key == "value" && last_key(path) == Some("rules") {
            return match table_at(doc.as_table(), path)
                .and_then(|t| t.get("kind"))
                .and_then(Item::as_str)
            {
                Some("network") => Some(vec!["tcp".into(), "udp".into()]),
                Some("rule_set") => Some(
                    doc.get("rule_sets")
                        .and_then(Item::as_table_like)
                        .map(|sets| sets.iter().map(|(name, _)| name.to_owned()).collect())
                        .unwrap_or_default(),
                ),
                _ => None,
            };
        }
        None
    }
    pub fn field_choices(
        &self,
        doc: &DocumentMut,
        key: &str,
        input: &TextInput,
    ) -> Option<Vec<Choice>> {
        self.field_choices_at(doc, &self.form.path, key, input)
    }

    pub fn field_choices_at(
        &self,
        doc: &DocumentMut,
        path: &[Part],
        key: &str,
        input: &TextInput,
    ) -> Option<Vec<Choice>> {
        let query = if input.replace {
            String::new()
        } else {
            input.text.to_lowercase()
        };
        let exclude_tun = doc
            .get("tun")
            .and_then(Item::as_table_like)
            .and_then(|table| table.get("name"))
            .and_then(Item::as_str)
            .filter(|name| !name.is_empty());
        let zh = crate::app::i18n::language() != crate::app::i18n::Language::English;

        let is_egress_interface = last_key(path) == Some("egress") && key == "interface";
        let is_group_interface = proxy_group_name(path).is_some() && key == "interface";
        let is_binding_name = matches!(path, [Part::Key(root), Part::Key(_)] if root == "process_bindings")
            && key == "name";
        let is_egress_gateway =
            last_key(path) == Some("egress") && matches!(key, "gateway" | "gateway6");

        if is_egress_interface || is_group_interface || is_binding_name || is_egress_gateway {
            let adapters = astra_platform::client_os::network_interfaces::adapters(exclude_tun)
                .unwrap_or_default();
            let mut choices = Vec::new();
            if is_egress_interface {
                let default_label = adapters
                    .iter()
                    .find(|a| a.is_default)
                    .map(|a| a.short_label());
                choices.push(Choice {
                    value: "auto".into(),
                    label: match default_label {
                        Some(def) => tr!("自动识别（推荐 · 当前: {}）", def),
                        None => t("自动识别（推荐）").to_owned(),
                    },
                });
                choices.push(Choice {
                    value: "system".into(),
                    label: t("跟随系统路由（非 TUN 模式不绑定网卡）").to_owned(),
                });
                push_adapter_choices(&mut choices, &adapters, &self.interfaces, zh);
            } else if is_group_interface {
                choices.push(Choice {
                    value: String::new(),
                    label: t("继承全局出口（默认）").to_owned(),
                });
                choices.push(Choice {
                    value: "auto".into(),
                    label: t("自动识别主物理网卡").to_owned(),
                });
                choices.push(Choice {
                    value: "system".into(),
                    label: t("跟随系统路由").to_owned(),
                });
                push_adapter_choices(&mut choices, &adapters, &self.interfaces, zh);
            } else if is_binding_name {
                push_adapter_choices(&mut choices, &adapters, &self.interfaces, zh);
            } else {
                let ipv6 = key == "gateway6";
                let current_gw = adapters.iter().find(|a| a.is_default).and_then(|a| {
                    if ipv6 {
                        a.gateway6.map(|ip| ip.to_string())
                    } else {
                        a.gateway4.map(|ip| ip.to_string())
                    }
                });
                choices.push(Choice {
                    value: "auto".into(),
                    label: match current_gw {
                        Some(gw) => tr!("自动识别（推荐 · 当前: {}）", gw),
                        None => t("自动识别（推荐）").to_owned(),
                    },
                });
                choices.push(Choice {
                    value: "none".into(),
                    label: t("无网关（直连链路 On-Link）").to_owned(),
                });
                for adapter in adapters.iter().filter(|a| a.connected) {
                    let gw = if ipv6 {
                        adapter.gateway6.map(|ip| ip.to_string())
                    } else {
                        adapter.gateway4.map(|ip| ip.to_string())
                    };
                    if let Some(ip) = gw {
                        if !choices.iter().any(|c| c.value == ip) {
                            choices.push(Choice {
                                label: tr!("{}（{} 当前网关）", ip, adapter.short_label()),
                                value: ip,
                            });
                        }
                    }
                }
            }
            if !query.is_empty() {
                choices.retain(|choice| {
                    choice.value.to_lowercase().contains(&query)
                        || choice.label.to_lowercase().contains(&query)
                });
            }
            return Some(choices);
        }

        let values = self.reference_values_at(doc, path, key).or_else(|| {
            self.current_spec_at(doc, path, key).ok().and_then(|s| match s.kind {
                Type::Choice(values) => Some(values.iter().map(|s| (*s).into()).collect()),
                Type::Boolean => Some(vec!["false".into(), "true".into()]),
                _ => None,
            })
        })?;
        let mut matches: Vec<_> = values
            .into_iter()
            .filter(|s| s.to_lowercase().contains(&query))
            .collect();
        if !query.is_empty() {
            matches.sort_by_key(|s| {
                !(s.to_lowercase().starts_with(&query)
                    || s.strip_prefix("proxy:")
                        .is_some_and(|tag| tag.to_lowercase().starts_with(&query)))
            });
        }
        Some(
            matches
                .into_iter()
                .map(|s| Choice {
                    label: s.clone(),
                    value: s,
                })
                .collect(),
        )
    }

    pub fn suggestions(
        &self,
        doc: &DocumentMut,
        key: &str,
        input: &TextInput,
    ) -> Option<Vec<String>> {
        self.field_choices(doc, key, input)
            .map(|choices| choices.into_iter().map(|c| c.value).collect())
    }
    pub fn new(name: String, text: String) -> Self {
        Self::new_config(name, text, None)
    }
    pub fn new_config(name: String, text: String, kind: Option<CoreKind>) -> Self {
        let mut editor = Self::from_source(name, text);
        editor.kind = kind;
        if kind != Some(CoreKind::Server) {
            match astra_platform::config_migration::core(&editor.original) {
                Ok(std::borrow::Cow::Owned(migrated)) => {
                    editor.lines = migrated.split('\n').map(str::to_owned).collect();
                }
                Ok(std::borrow::Cow::Borrowed(_)) => {}
                Err(error) => {
                    editor.migration_error = Some(error.to_string());
                    editor.banner_error.clone_from(&editor.migration_error);
                }
            }
        }
        editor.saved_document = editor.document().ok().map(std::sync::Arc::new);
        editor
    }
    fn from_source(name: String, text: String) -> Self {
        Self {
            lines: text.split('\n').map(str::to_owned).collect(),
            original: text,
            name,
            form: Form {
                flat: true,
                ..Default::default()
            },
            ..Default::default()
        }
    }
    pub fn new_nodes(name: String, text: String) -> Self {
        let mut editor = Self::from_source(name, text).with_kind(CoreKind::Core);
        editor.scope = EditorScope::Nodes;
        editor.saved_document = editor.document().ok().map(std::sync::Arc::new);
        editor
    }
    pub fn new_routing(name: String, text: String) -> Self {
        let mut editor = Self::from_source(name, text).with_kind(CoreKind::Core);
        editor.scope = EditorScope::Routing;
        editor.form.expanded_collections = vec!["rules".into()];
        if let Ok(doc) = editor.document() {
            if let Some(array) = collection(&doc, &[Part::Key("rules".into())]) {
                editor.form.expanded_rule_groups = rule_groups(array)
                    .into_iter()
                    .map(|group| group.0)
                    .collect();
            }
            editor.saved_document = Some(std::sync::Arc::new(doc));
        }
        editor
    }
    pub fn new_for_scope(
        name: String,
        text: String,
        kind: Option<CoreKind>,
        scope: EditorScope,
    ) -> Self {
        match scope {
            EditorScope::Config => Self::new_config(name, text, kind),
            EditorScope::Nodes => Self::new_nodes(name, text),
            EditorScope::Routing => Self::new_routing(name, text),
        }
    }
    pub(crate) fn set_original(&mut self, text: String) {
        self.new_file = false;
        if text == self.original {
            return;
        }
        let base = Self::new_for_scope(String::new(), text, self.kind, self.scope);
        self.original = base.original;
        self.saved_document = base.saved_document;
    }
    pub fn text(&self) -> String {
        self.lines.join("\n")
    }
    pub fn with_kind(mut self, kind: CoreKind) -> Self {
        self.kind = Some(kind);
        self
    }
    pub fn is_core(&self, doc: &DocumentMut) -> bool {
        self.kind
            .map(|k| k == CoreKind::Core)
            .unwrap_or_else(|| doc.get("listeners").is_none())
    }
    pub fn document(&self) -> Result<DocumentMut> {
        let text = self.text();
        if let Some(error) = &self.migration_error {
            if self.original == text {
                bail!("{error}");
            }
        }
        let parsed: DocumentMut = text
            .parse()
            .context(t("配置格式无法解析。原草稿已保留，请修复配置后重新打开"))?;
        match self.scope {
            EditorScope::Routing => crate::app::edit::parse_routing_editor_document(&text, t),
            EditorScope::Nodes => crate::app::edit::parse_nodes_editor_document(&text, t),
            EditorScope::Config => {
                crate::app::edit::parse_editor_document(&text, self.is_core(&parsed), t)
            }
        }
    }
    pub fn update(&mut self, mut doc: DocumentMut) {
        self.banner_error = None;
        self.form.marked_rules.clear();
        self.form.marked_nodes.clear();
        position_tables(doc.as_table_mut(), &mut 0);
        let text = doc.to_string();
        let previous = self.text();
        if text != previous {
            self.remember(previous);
        }
        self.lines = text.split('\n').map(str::to_owned).collect();
    }
    pub fn remember(&mut self, previous: String) {
        remember(&mut self.history, &mut self.future, previous, HISTORY_LIMIT);
    }
    /// Steps the draft back (or forward) one edit; fold state is clamped to what still exists.
    pub fn restore(&mut self, redo: bool) -> Result<()> {
        let previous = self.text();
        let (from, to) = if redo {
            (&mut self.future, &mut self.history)
        } else {
            (&mut self.history, &mut self.future)
        };
        let Some(text) = from.last() else {
            self.notice = Some(
                t(if redo {
                    "Nothing to redo"
                } else {
                    "Nothing to undo"
                })
                .into(),
            );
            return Ok(());
        };
        let text = if self.scope == EditorScope::Config && self.kind != Some(CoreKind::Server) {
            astra_platform::config_migration::core(text)?
        } else {
            std::borrow::Cow::Borrowed(text.as_str())
        };
        self.lines = text.split('\n').map(str::to_owned).collect();
        from.pop();
        to.push(previous);
        self.migration_error = None;
        self.banner_error = None;
        self.source_buffer = None;
        self.form.marked_rules.clear();
        self.form.marked_nodes.clear();
        self.form.guide = None;
        let doc = self.document()?;
        let count = collection(&doc, &[Part::Key("outbounds".into())]).map_or(0, |a| a.len());
        self.form.expanded_nodes.retain(|i| *i < count);
        self.form.selected = self
            .form
            .selected
            .min(self.visible_rows(&doc).len().saturating_sub(1));
        self.notice = Some(t(if redo { "Redone" } else { "Undone" }).into());
        Ok(())
    }
    pub fn normalize(&mut self) {
        self.row = 0;
        self.col = 0;
        if !matches!(self.form.mode, Mode::Browse) {
            if let Ok(doc) = self.document() {
                let path = self.form.path.clone();
                self.expand_rule_path(&doc, &path);
                if let Some(name) = rule_set_name(&path) {
                    if !self.form.expanded_rule_sets.iter().any(|key| key == name) {
                        self.form.expanded_rule_sets.push(name.into());
                    }
                }
                if let Some(name) = proxy_group_name(&path) {
                    if !self
                        .form
                        .expanded_proxy_groups
                        .iter()
                        .any(|key| key == name)
                    {
                        self.form.expanded_proxy_groups.push(name.into());
                    }
                }
            }
        }
        let platform = astra_model::document::Platform::current();
        if self
            .form
            .path
            .first()
            .is_some_and(|part| matches!(part, Part::Key(key) if !platform.option(None, key)))
            || matches!(&self.form.mode, Mode::Field { key, .. } if !platform.option(last_key(&self.form.path), key))
        {
            self.form.path.clear();
            self.form.mode = Mode::Browse;
        }
        if !self.form.flat {
            let mut target = self.form.path.clone();
            let key = match &self.form.mode {
                Mode::Field { key, .. } => Some(key.clone()),
                _ => match self
                    .document()
                    .ok()
                    .and_then(|doc| self.rows(&doc).get(self.form.selected).cloned())
                {
                    Some(Row::Field(spec)) => Some(spec.key),
                    Some(Row::Group { key, .. }) => {
                        target.push(Part::Key(key));
                        None
                    }
                    Some(Row::Entry { index }) => {
                        target.push(Part::Index(index));
                        None
                    }
                    None => None,
                },
            };
            if target.len() > 2 || key.is_some() {
                if let Some(index) = node_index(&target) {
                    self.expand_node(index);
                }
            }
            self.form.flat = true;
            self.form.stack.clear();
            if let Ok(doc) = self.document() {
                if let Some(key) = key {
                    self.focus_field(&doc, &target, &key);
                } else {
                    self.form.selected = self
                        .visible_rows(&doc)
                        .iter()
                        .position(|r| r.path() == target)
                        .unwrap_or(0);
                }
            }
        }
        if let Ok(doc) = self.document() {
            let count = doc
                .get("outbounds")
                .and_then(Item::as_array_of_tables)
                .map(|a| a.len())
                .unwrap_or(0);
            self.form.expanded_nodes.retain(|i| *i < count);
            self.form.selected = self
                .form
                .selected
                .min(self.visible_rows(&doc).len().saturating_sub(1));
        }
    }
    pub fn paste(&mut self, text: &str) {
        match &mut self.form.mode {
            Mode::Field { input, .. } | Mode::Header(input) | Mode::Search(input) => {
                input.insert(text)
            }
            _ => {}
        }
    }
    pub fn is_dirty(&self) -> bool {
        self.source_buffer.is_some() || self.text() != self.original
    }
    pub fn browsing(&self) -> bool {
        matches!(self.form.mode, Mode::Browse)
    }
    /// A member picker or delete confirmation is not a text field.
    pub fn accepts_text_input(&self) -> bool {
        matches!(
            self.form.mode,
            Mode::Field { .. }
                | Mode::Header(_)
                | Mode::Search(_)
                | Mode::Members { find: Some(_), .. }
        )
    }
    pub fn import(&mut self, text: String) -> Result<()> {
        let mut candidate =
            Self::new_for_scope(self.name.clone(), text, self.kind, self.scope);
        candidate.kind = self.kind;
        candidate.scope = self.scope;
        candidate.interfaces = self.interfaces.clone();
        candidate.node_tags = self.node_tags.clone();
        candidate.other_node_tags = self.other_node_tags.clone();
        candidate.source_path = self.source_path.clone();
        candidate.new_file = self.new_file;
        candidate.read_only = self.read_only;
        candidate.subscription_nodes = self.subscription_nodes.clone();
        if self.scope == EditorScope::Routing {
            for collection in &self.form.expanded_collections {
                if !candidate.form.expanded_collections.contains(collection) {
                    candidate.form.expanded_collections.push(collection.clone());
                }
            }
            for start in &self.form.expanded_rule_groups {
                if !candidate.form.expanded_rule_groups.contains(start) {
                    candidate.form.expanded_rule_groups.push(*start);
                }
            }
        } else {
            candidate.form.expanded_collections = self.form.expanded_collections.clone();
        }
        candidate.document()?;
        candidate.original = self.original.clone();
        candidate.saved_document.clone_from(&self.saved_document);
        candidate.history = std::mem::take(&mut self.history);
        candidate.remember(self.text());
        *self = candidate;
        Ok(())
    }
    pub fn cancel_input(&mut self) {
        self.form.mode = Mode::Browse;
        self.form.guide = None;
        self.form.rename_rule_set = None;
        self.form.rename_proxy_group = None;
        self.form.vim_g = false;
        self.form.vim_z = false;
    }
    pub fn can_close(&self) -> bool {
        self.scope == EditorScope::Config && self.source_buffer.is_none() && self.browsing()
    }
    pub fn find_again(&mut self, backwards: bool) -> Result<()> {
        let query = self.form.last_search.clone();
        if query.is_empty() {
            return Ok(());
        }
        self.search_direction(&query, backwards)
    }
    pub fn prepare_save(&mut self) -> Result<String> {
        if let Some(text) = self.source_buffer.clone() {
            self.import(text)?;
        }
        match self.form.mode {
            Mode::Field { .. } => self.commit_field()?,
            Mode::Browse => {}
            _ => bail!(t("请先确认或取消当前条目窗口，再保存配置")),
        }
        self.document()?;
        Ok(self.text())
    }
    /// Return the tag for the selected outbound row.
    pub fn selected_node_tag(&self) -> Result<String> {
        let doc = self.document()?;
        let rows = self.visible_rows(&doc);
        // Only the item's own row counts; its expanded field rows do not.
        let row = rows
            .get(self.form.selected)
            .context(t("Select a node to export"))?;
        let FlatRow::Node { index, .. } = row else {
            bail!(t("Select a node to export"));
        };
        collection(&doc, &[Part::Key("outbounds".into())])
            .and_then(|nodes| nodes.get(*index))
            .and_then(|node| node.get("tag"))
            .and_then(Item::as_str)
            .map(str::to_owned)
            .context(t("Selected node has no tag"))
    }

    /// Marked nodes are exported in source order; without marks use the cursor row.
    pub fn selected_node_tags(&self) -> Result<Vec<String>> {
        if self.form.marked_nodes.is_empty() {
            return Ok(vec![self.selected_node_tag()?]);
        }
        let doc = self.document()?;
        let tags: Vec<_> = collection(&doc, &[Part::Key("outbounds".into())])
            .into_iter()
            .flat_map(|nodes| nodes.iter())
            .filter_map(|node| node.get("tag").and_then(Item::as_str))
            .filter(|tag| {
                self.form
                    .marked_nodes
                    .iter()
                    .any(|marked| marked.as_str() == *tag)
            })
            .map(str::to_owned)
            .collect();
        anyhow::ensure!(
            tags.len() == self.form.marked_nodes.len()
                && self.form.marked_nodes.iter().all(|marked| tags
                    .iter()
                    .filter(|tag| *tag == marked)
                    .count()
                    == 1),
            t("Selected nodes changed; select them again")
        );
        Ok(tags)
    }

    pub fn export_selected_node(&self) -> Result<String> {
        crate::app::editor::export::selected_nodes(&self.text(), &self.selected_node_tags()?)
    }
    pub fn export_selected_node_share(&self) -> Result<String> {
        crate::app::editor::export::selected_nodes_share(&self.text(), &self.selected_node_tags()?)
    }

    /// Return the zero-based rule index for the selected rule row.
    pub fn selected_rule_index(&self) -> Result<usize> {
        let doc = self.document()?;
        let rows = self.visible_rows(&doc);
        // Only the item's own row counts; its expanded field rows do not.
        let row = rows
            .get(self.form.selected)
            .context(t("Select a rule to export"))?;
        let FlatRow::Rule { index, .. } = row else {
            bail!(t("Select a rule to export"));
        };
        anyhow::ensure!(
            collection(&doc, &[Part::Key("rules".into())])
                .is_some_and(|rules| *index < rules.len()),
            t("Select a rule to export")
        );
        Ok(*index)
    }

    /// Export the rule represented by the currently selected visible row.
    pub fn export_selected_rule(&self) -> Result<String> {
        let index = self.selected_rule_index()?;
        crate::app::editor::export::selected_rule(&self.text(), index)
    }

    pub fn schema_rows(&self, doc: &DocumentMut, path: &[Part]) -> Vec<Row> {
        crate::app::schema::rows_for_scope(
            doc,
            path,
            self.kind.unwrap_or(if self.is_core(doc) {
                CoreKind::Core
            } else {
                CoreKind::Server
            }),
            self.scope,
            astra_model::document::Platform::current(),
            t,
        )
    }
    pub fn rows(&self, doc: &DocumentMut) -> Vec<Row> {
        self.schema_rows(doc, &self.form.path)
    }
    pub fn expand_node(&mut self, index: usize) {
        if !self.form.expanded_nodes.contains(&index) {
            self.form.expanded_nodes.push(index);
        }
    }
    pub fn visible_rows(&self, doc: &DocumentMut) -> Vec<FlatRow> {
        let mut rows = Vec::new();
        self.flatten_table(doc, &[], &mut rows);
        rows
    }
    pub fn flatten_table(&self, doc: &DocumentMut, path: &[Part], output: &mut Vec<FlatRow>) {
        if path.len() > 32 {
            return;
        }
        if matches!(path, [Part::Key(key)] if key == "subscriptions") {
            output.push(FlatRow::UpdateSubscriptions);
            if self.scope == EditorScope::Config
                && doc
                    .get("subscriptions")
                    .and_then(Item::as_table_like)
                    .is_some_and(|t| !t.is_empty())
            {
                output.push(FlatRow::MigrateSubscriptions);
            }
        }
        if self.scope == EditorScope::Nodes
            && matches!(path, [Part::Key(key)] if key == "subscription")
            && doc.get("subscription").is_some()
        {
            output.push(FlatRow::UpdateSubscriptions);
        }
        for row in self.schema_rows(doc, path) {
            match row {
                Row::Field(spec) => output.push(FlatRow::Field {
                    path: path.to_vec(),
                    spec,
                }),
                Row::Group { key, label } => {
                    let mut child = path.to_vec();
                    child.push(Part::Key(key.clone()));
                    if path.is_empty() && matches!(key.as_str(), "outbounds" | "rules") {
                        output.push(FlatRow::Collection {
                            path: child.clone(),
                            label,
                        });
                        if self.scope == EditorScope::Config && key == "outbounds" {
                            output.push(FlatRow::SplitInlineNodes);
                        }
                        if key == "rules" && !self.form.expanded_collections.contains(&key) {
                            continue;
                        }
                        let count = collection(doc, &child).map(|a| a.len()).unwrap_or(0);
                        if self.scope == EditorScope::Nodes && key == "outbounds" && count == 0 {
                            output.push(FlatRow::Info {
                                path: child.clone(),
                                label: t("No nodes yet · n add · Ctrl-I import").into(),
                            });
                        }
                        if let Some(array) = collection(doc, &child) {
                            let groups = if key == "rules" {
                                rule_groups(array)
                            } else {
                                vec![]
                            };
                            let mut group = 0;
                            for (index, table) in array.iter().enumerate() {
                                if key == "rules" {
                                    while index > groups[group].1 {
                                        group += 1;
                                    }
                                    let (start, end, label) = groups[group];
                                    if index == start {
                                        output.push(FlatRow::RuleGroup {
                                            start,
                                            end,
                                            label: t(label).into(),
                                        });
                                    }
                                    if !self.form.expanded_rule_groups.contains(&start) {
                                        continue;
                                    }
                                }
                                let mut item = child.clone();
                                item.push(Part::Index(index));
                                if key == "outbounds" {
                                    let tag = table.get("tag").map(scalar).unwrap_or_default();
                                    let kind = table
                                        .get("config")
                                        .and_then(Item::as_table_like)
                                        .and_then(|c| c.get("protocol"))
                                        .or_else(|| table.get("kind"))
                                        .map(scalar)
                                        .unwrap_or_default();
                                    output.push(FlatRow::Node {
                                        index,
                                        label: tr!("节点 {} · {} [{}]", index + 1, tag, kind),
                                    });
                                    if self.form.expanded_nodes.contains(&index) {
                                        self.flatten_table(doc, &item, output);
                                    }
                                } else {
                                    let label = tr!(
                                        "规则 {} · {} {} → {}",
                                        index + 1,
                                        table.get("kind").map(scalar).unwrap_or_default(),
                                        table.get("value").map(scalar).unwrap_or_default(),
                                        table.get("action").map(scalar).unwrap_or_default()
                                    );
                                    output.push(FlatRow::Rule { index, label });
                                    self.flatten_table(doc, &item, output);
                                }
                            }
                        }
                    } else if matches!(key.as_str(), "listeners" | "users") {
                        output.push(FlatRow::Collection {
                            path: child.clone(),
                            label,
                        });
                        if let Some(array) = collection(doc, &child) {
                            for (index, table) in array.iter().enumerate() {
                                let mut item = child.clone();
                                item.push(Part::Index(index));
                                let entry_label = if key == "listeners" {
                                    let tag = table.get("tag").map(scalar).unwrap_or_default();
                                    let listen =
                                        table.get("listen").map(scalar).unwrap_or_default();
                                    let protocol =
                                        table.get("protocol").map(scalar).unwrap_or_default();
                                    format!("#{} {} · {} [{}]", index + 1, tag, listen, protocol)
                                } else {
                                    let ident = table
                                        .get("name")
                                        .or_else(|| table.get("username"))
                                        .or_else(|| table.get("id"))
                                        .map(scalar)
                                        .unwrap_or_default();
                                    format!("#{} {}", index + 1, ident)
                                };
                                output.push(FlatRow::Section {
                                    path: item.clone(),
                                    label: entry_label,
                                });
                                self.flatten_table(doc, &item, output);
                            }
                        }
                    } else {
                        output.push(FlatRow::Section {
                            path: child.clone(),
                            label: label.clone(),
                        });
                        if self.scope == EditorScope::Nodes
                            && child == vec![Part::Key("subscription".into())]
                            && doc.get("subscription").is_none()
                        {
                            continue;
                        }
                        if child.len() == 1
                            && matches!(key.as_str(), "proxy_groups" | "rule_sets")
                            && !self.form.expanded_collections.contains(&key)
                        {
                            continue;
                        }
                        if self.scope == EditorScope::Nodes
                            && child == vec![Part::Key("proxy_groups".into())]
                            && doc
                                .get("proxy_groups")
                                .and_then(Item::as_table_like)
                                .is_none_or(|t| t.is_empty())
                        {
                            output.push(FlatRow::Info {
                                path: child.clone(),
                                label: t("No proxy groups · n add").into(),
                            });
                            continue;
                        }
                        if let Some(name) = rule_set_name(&child) {
                            if child.len() == 2
                                && !self.form.expanded_rule_sets.iter().any(|key| key == name)
                            {
                                continue;
                            }
                        }
                        if let Some(name) = proxy_group_name(&child) {
                            if child.len() == 2
                                && !self
                                    .form
                                    .expanded_proxy_groups
                                    .iter()
                                    .any(|key| key == name)
                            {
                                continue;
                            }
                        }
                        self.flatten_table(doc, &child, output);
                        if key == "headers"
                            || (path.is_empty()
                                && (key == "subscriptions" || key == "process_bindings"))
                        {
                            output.push(FlatRow::AddHeader { path: child });
                        }
                    }
                }
                Row::Entry { .. } => {}
            }
        }
        let source = if path.len() == 2 && path.first() == Some(&Part::Key("subscriptions".into()))
        {
            last_key(path)
        } else {
            None
        };
        if let Some(source) = source {
            let url = table_at(doc.as_table(), path)
                .and_then(|v| v.get("url"))
                .and_then(Item::as_str)
                .unwrap_or_default();
            let nodes = self
                .subscription_nodes
                .get(source)
                .map(|v| {
                    if v.url == url {
                        v.tags.clone()
                    } else {
                        Vec::new()
                    }
                })
                .unwrap_or_else(|| {
                    table_at(doc.as_table(), path)
                        .and_then(|v| v.get("managed_nodes"))
                        .and_then(Item::as_array)
                        .map(|v| {
                            v.iter()
                                .filter_map(|v| v.as_str().map(str::to_owned))
                                .collect()
                        })
                        .unwrap_or_default()
                });
            output.push(FlatRow::Info {
                path: path.to_vec(),
                label: tr!("Subscription nodes ({})", nodes.len()),
            });
            if nodes.is_empty() {
                output.push(FlatRow::Info {
                    path: path.to_vec(),
                    label: t("No nodes available · save and update subscription").into(),
                });
            }
            for node in nodes {
                output.push(FlatRow::Info {
                    path: path.to_vec(),
                    label: format!("  • {node}"),
                });
            }
        }
    }
    pub fn focus_field(&mut self, doc: &DocumentMut, path: &[Part], key: &str) {
        self.expand_rule_path(doc, path);
        if let Some(name) = proxy_group_name(path) {
            if !self
                .form
                .expanded_proxy_groups
                .iter()
                .any(|key| key == name)
            {
                self.form.expanded_proxy_groups.push(name.into());
            }
        }
        if let Some(name) = rule_set_name(path) {
            if !self.form.expanded_rule_sets.iter().any(|key| key == name) {
                self.form.expanded_rule_sets.push(name.to_owned());
            }
        }
        if let Some(index) = node_index(path) {
            self.expand_node(index);
        }
        if let Some(selected) = self.visible_rows(doc).iter().position(
            |r| matches!(r,FlatRow::Field{path:p,spec,..} if p == path && spec.key == key),
        ) {
            self.form.selected = selected;
        }
    }
    pub fn focus_item(&mut self, doc: &DocumentMut, kind: &str, index: usize) {
        let mut path = collection_path(kind);
        path.push(Part::Index(index));
        self.expand_rule_path(doc, &path);
        if let Some(selected) = self.visible_rows(doc).iter().position(|r| match r {
            FlatRow::Node { index: i, .. } => kind == "outbounds" && *i == index,
            FlatRow::Rule { index: i, .. } => kind == "rules" && *i == index,
            _ => false,
        }) {
            self.form.selected = selected;
        }
    }
    pub fn expand_rule_path(&mut self, doc: &DocumentMut, path: &[Part]) {
        if let Some(Part::Key(root)) = path.first() {
            if matches!(root.as_str(), "proxy_groups" | "rules" | "rule_sets")
                && !self.form.expanded_collections.contains(root)
            {
                self.form.expanded_collections.push(root.clone());
            }
            if root == "rules" {
                if let Some(Part::Index(index)) = path.get(1) {
                    if let Some(array) = collection(doc, &[Part::Key("rules".into())]) {
                        if let Some((start, _, _)) = rule_groups(array)
                            .into_iter()
                            .find(|(start, end, _)| (*start..=*end).contains(index))
                        {
                            if !self.form.expanded_rule_groups.contains(&start) {
                                self.form.expanded_rule_groups.push(start);
                            }
                        }
                    }
                }
            }
        }
    }
    pub fn collapse_selection(&mut self, doc: &DocumentMut, row: &FlatRow) {
        let path = row.path();
        if let Some(index) = row.node() {
            self.collapse_node(doc, index);
            return;
        }
        if let Some(name) = proxy_group_name(&path) {
            let open = self
                .form
                .expanded_proxy_groups
                .iter()
                .any(|key| key == name);
            self.form.expanded_proxy_groups.retain(|key| key != name);
            if !open {
                self.form
                    .expanded_collections
                    .retain(|key| key != "proxy_groups");
            }
            let target = if open {
                path[..2].to_vec()
            } else {
                path[..1].to_vec()
            };
            self.form.selected = self
                .visible_rows(doc)
                .iter()
                .position(|r| r.path() == target)
                .unwrap_or(0);
            return;
        }
        if let Some(name) = rule_set_name(&path) {
            let open = self.form.expanded_rule_sets.iter().any(|key| key == name);
            self.form.expanded_rule_sets.retain(|key| key != name);
            if matches!(row, FlatRow::Section { .. }) && !open {
                self.form
                    .expanded_collections
                    .retain(|key| key != "rule_sets");
            }
            self.form.selected = self.visible_rows(doc).iter().position(|row| matches!(row,FlatRow::Section {path,..} if if open {rule_set_name(path) == Some(name)} else {path == &vec![Part::Key("rule_sets".into())]})).unwrap_or(0);
            return;
        }
        let rules_path = vec![Part::Key("rules".into())];
        if path.starts_with(&rules_path) {
            let group_start = match row {
                FlatRow::RuleGroup { start, .. } => Some(*start),
                _ => {
                    if let Some(Part::Index(index)) = path.get(1) {
                        collection(doc, &rules_path).and_then(|array| {
                            rule_groups(array)
                                .into_iter()
                                .find(|(s, e, _)| (*s..=*e).contains(index))
                                .map(|v| v.0)
                        })
                    } else {
                        None
                    }
                }
            };
            if let Some(start) =
                group_start.filter(|start| self.form.expanded_rule_groups.contains(start))
            {
                self.form.expanded_rule_groups.retain(|key| *key != start);
                self.form.selected = self
                    .visible_rows(doc)
                    .iter()
                    .position(|row| matches!(row,FlatRow::RuleGroup {start:s,..} if *s == start))
                    .unwrap_or(0);
                return;
            }
            self.form.expanded_collections.retain(|key| key != "rules");
        } else if path == vec![Part::Key("rule_sets".into())]
            || path == vec![Part::Key("proxy_groups".into())]
        {
            self.form
                .expanded_collections
                .retain(|key| Some(key.as_str()) != last_key(&path));
        } else {
            return;
        }
        self.form.selected = self.visible_rows(doc).iter().position(|row| matches!(row,FlatRow::Collection {path:p,..} | FlatRow::Section {path:p,..} if *p == path[..1])).unwrap_or(0);
    }
    pub fn collapse_node(&mut self, doc: &DocumentMut, index: usize) {
        self.form.expanded_nodes.retain(|i| *i != index);
        self.focus_item(doc, "outbounds", index);
    }
    pub fn current_spec(&self, doc: &DocumentMut, key: &str) -> Result<Spec> {
        self.current_spec_at(doc, &self.form.path, key)
    }
    pub fn current_spec_at(&self, doc: &DocumentMut, path: &[Part], key: &str) -> Result<Spec> {
        self.schema_rows(doc, path)
            .into_iter()
            .find_map(|r| {
                if let Row::Field(s) = r {
                    if s.key == key {
                        Some(s)
                    } else {
                        None
                    }
                } else {
                    None
                }
            })
            .context(t("字段已不存在"))
    }
    pub fn field_item(spec: &Spec, input: &str, remove: bool) -> Result<Item> {
        Ok(match &spec.kind {
            Type::Number(min, max) if !remove => {
                let n: i64 = input.parse().context(t("请输入整数"))?;
                anyhow::ensure!(
                    (*min..=*max).contains(&n),
                    tr!("{} 必须在 {}–{} 之间", spec.label, min, max)
                );
                value(n)
            }
            Type::Choice(choices) if !remove => {
                anyhow::ensure!(
                    choices.contains(&input),
                    tr!("请用 ↑↓ 选择支持的值：{}", choices.join(", "))
                );
                value(input)
            }
            Type::StringList if !remove => {
                let parsed: DocumentMut = format!("values = {input}")
                    .parse()
                    .context(t("请输入 TOML 字符串列表，例如 [\"en0\", \"eth0\"]"))?;
                let array = parsed["values"].as_array().context(t("必须是字符串列表"))?;
                anyhow::ensure!(
                    array.iter().all(|value| value.as_str().is_some()),
                    t("列表中的值必须是字符串")
                );
                Item::Value(toml_edit::Value::Array(array.clone()))
            }
            Type::Boolean if !remove => {
                value(input.parse::<bool>().context(t("请选择 true 或 false"))?)
            }
            _ => {
                anyhow::ensure!(
                    !spec.required || !input.trim().is_empty(),
                    tr!("{} 不能为空", spec.label)
                );
                value(input)
            }
        })
    }
    pub fn replace_outbound_fields(table: &mut dyn TableLike, input: &str) {
        let dialer = table
            .get("dialer_proxy")
            .or_else(|| table.get("dialer-proxy"))
            .cloned();
        let tag = table.get("tag").cloned();
        let replacement = outbound_template(input, "edge");
        let keys: Vec<String> = table.iter().map(|(k, _)| k.to_owned()).collect();
        for k in keys {
            table.remove(&k);
        }
        for (k, v) in replacement.iter() {
            table.insert(k, v.clone());
        }
        if let Some(dialer) = dialer {
            table.insert("dialer_proxy", dialer);
        }
        if let Some(tag) = tag {
            table.insert("tag", tag);
        }
    }
    pub fn replace_native_fields(table: &mut dyn TableLike, input: &str) {
        let shared: Vec<_> = ["server", "port", "uuid", "password"]
            .into_iter()
            .filter_map(|key| table.get(key).cloned().map(|v| (key, v)))
            .collect();
        let tls = table.get("tls").cloned();
        let mut replacement = native_config(input);
        for (key, item) in shared {
            if replacement.contains_key(key) {
                replacement.insert(key, item);
            }
        }
        if input != "shadowsocks" {
            if let Some(tls) = tls {
                replacement.insert("tls", tls);
            } else if let Some(server) = replacement
                .get("server")
                .and_then(Item::as_str)
                .map(str::to_owned)
            {
                replacement["tls"]["server_name"] = value(server);
            }
        }
        let keys: Vec<String> = table.iter().map(|(k, _)| k.to_owned()).collect();
        for k in keys {
            table.remove(&k);
        }
        for (k, v) in replacement.iter() {
            table.insert(k, v.clone());
        }
    }
    pub fn commit_field(&mut self) -> Result<()> {
        let Mode::Field { key, input, .. } = &self.form.mode else {
            return Ok(());
        };
        let key = key.clone();
        let mut doc = self.document()?;
        let mut text = input
            .candidate
            .clone()
            .filter(|candidate| {
                self.suggestions(&doc, &key, input)
                    .is_some_and(|values| values.contains(candidate))
            })
            .unwrap_or_else(|| input.text.clone());
        if self.scope == EditorScope::Routing {
            if matches!(key.as_str(), "action" | "default_action") {
                text = match text.as_str() {
                    "DIRECT" | "proxy:DIRECT" => "direct".into(),
                    "REJECT" | "proxy:REJECT" => "block".into(),
                    "PROXY" => "proxy:PROXY".into(),
                    tag if !matches!(tag, "direct" | "block")
                        && !tag.starts_with("proxy:")
                        && self.node_tags.iter().any(|known| known == tag) =>
                    {
                        format!("proxy:{tag}")
                    }
                    _ => text,
                };
                astra_model::config::routing::parse_action(&text)?;
            } else if key == "value" && last_key(&self.form.path) == Some("rules") {
                let kind = table_at(doc.as_table(), &self.form.path)
                    .and_then(|rule| rule.get("kind"))
                    .and_then(Item::as_str)
                    .context(t("匹配类型"))?;
                astra_model::config::routing::RuleSpec::validate_value(kind, &text)?;
            }
        }
        let input = if proxy_group_name(&self.form.path).is_some()
            && key == "interface"
            && text.trim().eq_ignore_ascii_case("inherit")
        {
            String::new()
        } else {
            text
        };
        let spec = self.current_spec(&doc, &key)?;
        if (key == "interface"
            && (last_key(&self.form.path) == Some("egress")
                || proxy_group_name(&self.form.path).is_some()))
            || (matches!(
                self.form.path.as_slice(),
                [Part::Key(root), Part::Key(_)] if root == "process_bindings"
            ) && key == "name")
        {
            anyhow::ensure!(
                input.len() <= 256 && !input.contains('\0') && !input.chars().any(char::is_control),
                t("网卡名称不能包含控制字符且不超过 256 字节")
            );
        } else if last_key(&self.form.path) == Some("egress") && key == "gateway" {
            let trimmed = input.trim();
            if !trimmed.is_empty()
                && !trimmed.eq_ignore_ascii_case("auto")
                && !trimmed.eq_ignore_ascii_case("none")
            {
                trimmed
                    .parse::<std::net::Ipv4Addr>()
                    .context(t("请输入有效的 IPv4 网关地址，或 auto / none"))?;
            }
        } else if last_key(&self.form.path) == Some("egress") && key == "gateway6" {
            let trimmed = input.trim();
            if !trimmed.is_empty()
                && !trimmed.eq_ignore_ascii_case("auto")
                && !trimmed.eq_ignore_ascii_case("none")
            {
                trimmed
                    .parse::<std::net::Ipv6Addr>()
                    .context(t("请输入有效的 IPv6 网关地址，或 auto / none"))?;
            }
        }
        let previous_tag = if key == "tag" && node_index(&self.form.path).is_some() {
            let previous = table_at(doc.as_table(), &self.form.path)
                .and_then(|t| t.get("tag"))
                .and_then(Item::as_str)
                .unwrap_or("")
                .to_owned();
            anyhow::ensure!(
                input == previous
                    || (!proxy_targets(&doc).contains(&input)
                        && !self.other_node_tags.contains(&input)),
                t("Proxy target name already exists")
            );
            Some(previous)
        } else {
            None
        };
        if key == "selected" && proxy_group_name(&self.form.path).is_some() && !input.is_empty() {
            anyhow::ensure!(
                self.reference_values(&doc, &key)
                    .is_some_and(|v| v.contains(&input)),
                t("Select a member of this group")
            );
        }
        let remove = input.is_empty() && !spec.required;
        let item = Self::field_item(&spec, &input, remove)?;
        if key == "mode" && input == "relay" && proxy_group_name(&self.form.path).is_some() {
            let group = table_at_mut(doc.as_table_mut(), &self.form.path)?;
            for field in [
                "selected",
                "include_all",
                "include_all_groups",
                "filter",
                "exclude_filter",
            ] {
                group.remove(field);
            }
        }

        if !remove
            && last_key(&self.form.path) == Some("tls")
            && table_at(doc.as_table(), &self.form.path).is_none()
        {
            let parent = &self.form.path[..self.form.path.len() - 1];
            let server = table_at(doc.as_table(), parent)
                .and_then(|t| t.get("server"))
                .and_then(Item::as_str)
                .unwrap_or("node.example.com")
                .to_owned();
            table_at_mut(doc.as_table_mut(), &self.form.path)?.insert("server_name", value(server));
        }
        let rule_set_default =
            if key == "kind" && input == "rule_set" && last_key(&self.form.path) == Some("rules") {
                Some(
                    doc.get("rule_sets")
                        .and_then(Item::as_table_like)
                        .and_then(|sets| sets.iter().next().map(|(name, _)| name.to_owned()))
                        .context(t("Create a rule set before adding a reference"))?,
                )
            } else {
                None
            };
        if remove {
            if table_at(doc.as_table(), &self.form.path).is_some() {
                table_at_mut(doc.as_table_mut(), &self.form.path)?.remove(&key);
            }
        } else {
            let table = table_at_mut(doc.as_table_mut(), &self.form.path)?;
            // Retain the existing field's whitespace and trailing comment.
            let mut item = item;
            if let (Some(old), Some(new)) = (
                table.get(&key).and_then(Item::as_value),
                item.as_value_mut(),
            ) {
                *new.decor_mut() = old.decor().clone();
            }
            if key == "kind"
                && matches!(self.form.path.as_slice(), [Part::Key(root), Part::Key(_)] if root=="process_bindings")
            {
                if input != "proxy" {
                    table.remove("tag");
                }
                if input != "interface" {
                    table.remove("name");
                }
            }
            let previous = table.get(&key).map(scalar).unwrap_or_default();
            if key == "kind"
                && matches!(self.form.path.last(), Some(Part::Index(_)))
                && last_key(&self.form.path) == Some("outbounds")
                && previous != input
            {
                Self::replace_outbound_fields(table, &input);
            } else if key == "protocol"
                && last_key(&self.form.path) == Some("config")
                && previous != input
            {
                Self::replace_native_fields(table, &input);
            } else {
                replace_field(table, &key, item);
                if key == "kind"
                    && last_key(&self.form.path) == Some("transport")
                    && previous != input
                {
                    if input != "xhttp" {
                        table.remove("mode");
                    }
                    if matches!(input.as_str(), "tcp" | "grpc") {
                        table.remove("headers");
                        table.remove("path");
                    }
                    if input == "tcp" {
                        table.remove("host");
                    }
                    if input != "grpc" {
                        table.remove("service_name");
                    }
                }
                if key == "kind"
                    && last_key(&self.form.path) == Some("rules")
                    && previous != input
                    && !([
                        "domain_exact",
                        "domain_suffix",
                        "domain_subdomain",
                        "domain_keyword",
                    ]
                    .contains(&previous.as_str())
                        && [
                            "domain_exact",
                            "domain_suffix",
                            "domain_subdomain",
                            "domain_keyword",
                        ]
                        .contains(&input.as_str()))
                {
                    let default = match input.as_str() {
                        "port" => "443",
                        "network" => "tcp",
                        "ip_cidr" => "10.0.0.0/8",
                        "geoip" => "CN",
                        "geosite" => "cn",
                        "domain_regex" => r"^example\.com$",
                        "domain_pattern" => "*.example.com",
                        "rule_set" => rule_set_default.as_deref().unwrap(),
                        "process_name" => "browser.exe",
                        "process_path" => {
                            if cfg!(windows) {
                                "C:/Program Files/Browser/browser.exe"
                            } else {
                                "/usr/bin/browser"
                            }
                        }
                        _ => "example.com",
                    };
                    replace_field(table, "value", value(default));
                }
            }
        }
        if let Some(previous) = previous_tag {
            if previous != input {
                rename_proxy_references(&mut doc, &previous, &input);
            }
        }
        self.update(doc);
        self.form.mode = Mode::Browse;
        let path = self.form.path.clone();
        let doc = self.document()?;
        self.focus_field(&doc, &path, &key);
        Ok(())
    }
    pub fn enter(&mut self, expand_only: bool) -> Result<()> {
        let mut doc = self.document()?;
        let Some(row) = self.visible_rows(&doc).get(self.form.selected).cloned() else {
            return Ok(());
        };
        match row {
            FlatRow::RuleGroup { start, .. } => {
                if self.form.expanded_rule_groups.contains(&start) && !expand_only {
                    self.form.expanded_rule_groups.retain(|key| *key != start);
                } else if !self.form.expanded_rule_groups.contains(&start) {
                    self.form.expanded_rule_groups.push(start);
                }
            }
            FlatRow::Collection { path, .. } | FlatRow::Section { path, .. }
                if path == vec![Part::Key("proxy_groups".into())]
                    || path == vec![Part::Key("rules".into())]
                    || path == vec![Part::Key("rule_sets".into())] =>
            {
                let key = last_key(&path).unwrap().to_owned();
                if self.form.expanded_collections.contains(&key) && !expand_only {
                    self.form.expanded_collections.retain(|item| item != &key);
                } else if !self.form.expanded_collections.contains(&key) {
                    self.form.expanded_collections.push(key);
                }
            }
            FlatRow::Field { path, spec, .. } => {
                if proxy_group_name(&path).is_some() && spec.key == "members" {
                    let name = proxy_group_name(&path).unwrap();
                    let chosen: Vec<String> = table_at(doc.as_table(), &path)
                        .and_then(|g| g.get("members"))
                        .and_then(Item::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|m| m.as_str().map(str::to_owned))
                                .collect()
                        })
                        .unwrap_or_default();
                    let mut options = self.merged_proxy_targets(&doc);
                    options.extend(["DIRECT".into(), "REJECT".into()]);
                    options.extend(chosen.iter().cloned());
                    options.sort();
                    options.dedup();
                    // A built-in group keeps its own terminal outbound as a choice.
                    options.retain(|v| v != name || astra_model::groups::builtin(name));
                    self.form.path = path;
                    self.form.mode = Mode::Members {
                        options,
                        chosen,
                        cursor: 0,
                        find: None,
                    };
                    return Ok(());
                }
                let current = table_at(doc.as_table(), &path)
                    .and_then(|t| t.get(&spec.key))
                    .map(scalar)
                    .unwrap_or(spec.default);
                let toggle = matches!(spec.kind, Type::Boolean);
                let input = if toggle {
                    // Booleans flip in place instead of opening a true/false picker.
                    TextInput::new((current != "true").to_string())
                } else {
                    TextInput::new(current)
                };
                self.form.path = path;
                self.form.mode = Mode::Field {
                    key: spec.key,
                    input,
                    reveal: false,
                    error: None,
                };
                if toggle {
                    let result = self.commit_field();
                    if result.is_err() {
                        self.form.mode = Mode::Browse;
                    }
                    return result;
                }
            }
            FlatRow::Node { index, .. } => {
                if self.form.expanded_nodes.contains(&index) && !expand_only {
                    self.collapse_node(&doc, index);
                } else {
                    self.expand_node(index);
                }
            }
            FlatRow::AddHeader { path } => {
                self.form.path = path;
                self.form.mode = Mode::Header(TextInput::default());
            }
            FlatRow::Section { path, .. } if rule_set_name(&path).is_some() => {
                let name = rule_set_name(&path).unwrap().to_owned();
                if self.form.expanded_rule_sets.contains(&name) && !expand_only {
                    self.form.expanded_rule_sets.retain(|key| key != &name);
                } else if !self.form.expanded_rule_sets.contains(&name) {
                    self.form.expanded_rule_sets.push(name);
                }
            }
            FlatRow::Section { path, .. } if proxy_group_name(&path).is_some() => {
                let name = proxy_group_name(&path).unwrap().to_owned();
                if self.form.expanded_proxy_groups.contains(&name) && !expand_only {
                    self.form.expanded_proxy_groups.retain(|key| key != &name);
                } else if !self.form.expanded_proxy_groups.contains(&name) {
                    self.form.expanded_proxy_groups.push(name);
                }
            }
            FlatRow::Section { path, .. }
                if self.scope == EditorScope::Nodes
                    && path == vec![Part::Key("subscription".into())] =>
            {
                if doc.get("subscription").is_none() {
                    let mut sub = Table::new();
                    sub["url"] = value("");
                    sub["interval"] = value(3600);
                    doc.insert("subscription", Item::Table(sub));
                    self.update(doc);
                    let doc = self.document()?;
                    self.focus_field(&doc, &path, "url");
                    self.enter(false)?;
                } else {
                    self.form.selected =
                        (self.form.selected + 1).min(self.visible_rows(&doc).len().saturating_sub(1));
                }
            }
            FlatRow::Section { path, .. }
                if matches!(
                    last_key(&path),
                    Some("tls" | "system_proxy" | "tun" | "dns" | "tproxy" | "redirect")
                ) =>
            {
                let (Part::Key(key), parent) = path.split_last().context(t("TLS 参数路径无效"))?
                else {
                    bail!(t("TLS 参数路径无效"));
                };
                let server = table_at(doc.as_table(), parent)
                    .and_then(|t| t.get("server"))
                    .and_then(Item::as_str)
                    .unwrap_or("node.example.com")
                    .to_owned();
                let table = table_at_mut(doc.as_table_mut(), parent)?;
                if table.get(key).is_some() {
                    table.remove(key);
                } else {
                    let mut tls = Table::new();
                    if key == "tls" {
                        tls["server_name"] = value(server);
                    }
                    if key == "tproxy" || key == "redirect" {
                        tls["listen"] = value("0.0.0.0:7893");
                    }
                    table.insert(key, Item::Table(tls));
                }
                self.update(doc);
            }
            FlatRow::Collection { .. } | FlatRow::Rule { .. } => {
                self.form.selected =
                    (self.form.selected + 1).min(self.visible_rows(&doc).len().saturating_sub(1));
            }
            FlatRow::UpdateSubscriptions
            | FlatRow::MigrateSubscriptions
            | FlatRow::SplitInlineNodes
            | FlatRow::Info { .. }
            | FlatRow::Section { .. } => {}
        }
        Ok(())
    }
    pub fn expand_all(&mut self, doc: &DocumentMut) {
        self.form.expanded_collections =
            vec!["rules".into(), "rule_sets".into(), "proxy_groups".into()];
        self.form.expanded_rule_groups = collection(doc, &[Part::Key("rules".into())])
            .map(|a| rule_groups(a).into_iter().map(|v| v.0).collect())
            .unwrap_or_default();
        self.form.expanded_rule_sets = doc
            .get("rule_sets")
            .and_then(Item::as_table_like)
            .map(|t| t.iter().map(|(name, _)| name.to_owned()).collect())
            .unwrap_or_default();
        self.form.expanded_proxy_groups = doc
            .get("proxy_groups")
            .and_then(Item::as_table_like)
            .map(|t| t.iter().map(|(name, _)| name.to_owned()).collect())
            .unwrap_or_default();
        self.form.expanded_nodes = (0..collection(doc, &[Part::Key("outbounds".into())])
            .map(|a| a.len())
            .unwrap_or(0))
            .collect();
    }
    /// Identifies a row independently of fold state.
    pub fn row_id(row: &FlatRow) -> (Path, String) {
        let kind = match row {
            FlatRow::Field { spec, .. } => spec.key.clone(),
            FlatRow::Info { label, .. } => format!("info:{label}"),
            FlatRow::RuleGroup { start, .. } => format!("group:{start}"),
            FlatRow::AddHeader { .. } => "add".into(),
            FlatRow::UpdateSubscriptions => "update".into(),
            FlatRow::MigrateSubscriptions => "migrate_subscriptions".into(),
            FlatRow::SplitInlineNodes => "split_inline_nodes".into(),
            _ => String::new(),
        };
        (row.path(), kind)
    }
    pub fn search_text(doc: &DocumentMut, row: &FlatRow) -> String {
        match row {
            FlatRow::Field { path, spec, .. } => {
                let value = table_at(doc.as_table(), path)
                    .and_then(|t| t.get(&spec.key))
                    .filter(|_| !spec.secret())
                    .map(scalar)
                    .unwrap_or_default();
                format!("{} {} {value}", spec.label, spec.key)
            }
            FlatRow::Collection { label, .. }
            | FlatRow::Node { label, .. }
            | FlatRow::Rule { label, .. }
            | FlatRow::RuleGroup { label, .. }
            | FlatRow::Section { label, .. }
            | FlatRow::Info { label, .. } => label.clone(),
            FlatRow::SplitInlineNodes => t("Split inline outbounds to .nodes.toml").to_owned(),
            FlatRow::MigrateSubscriptions => t("Migrate subscriptions to node files").to_owned(),
            FlatRow::AddHeader { .. } | FlatRow::UpdateSubscriptions => String::new(),
        }
        .to_lowercase()
    }
    /// Jumps to the next row containing `query`, opening folds on the way when needed.
    pub fn search(&mut self, query: &str) -> Result<()> {
        self.search_direction(query, false)
    }
    pub fn search_direction(&mut self, query: &str, backwards: bool) -> Result<()> {
        let doc = self.document()?;
        let query = query.to_lowercase();
        let current = self
            .visible_rows(&doc)
            .get(self.form.selected)
            .map(Self::row_id);
        let mut all = self.clone();
        all.expand_all(&doc);
        let rows = all.visible_rows(&doc);
        let start = current
            .and_then(|id| rows.iter().position(|row| Self::row_id(row) == id))
            .unwrap_or(if backwards {
                0
            } else {
                rows.len().saturating_sub(1)
            });
        let Some(target) = (1..=rows.len())
            .map(|offset| {
                &rows[if backwards {
                    (start + rows.len() - offset) % rows.len()
                } else {
                    (start + offset) % rows.len()
                }]
            })
            .find(|row| Self::search_text(&doc, row).contains(&query))
        else {
            self.notice = Some(tr!("No match for \"{}\"", query));
            return Ok(());
        };
        let id = Self::row_id(target);
        let inside = matches!(
            target,
            FlatRow::Field { .. } | FlatRow::Info { .. } | FlatRow::AddHeader { .. }
        );
        self.reveal(&doc, &id.0, inside);
        if let FlatRow::RuleGroup { start, .. } = target {
            if !self.form.expanded_rule_groups.contains(start) {
                self.form.expanded_rule_groups.push(*start);
            }
        }
        if let Some(at) = self
            .visible_rows(&doc)
            .iter()
            .position(|row| Self::row_id(row) == id)
        {
            self.form.selected = at;
        }
        Ok(())
    }
    /// Opens every fold that hides the row at `path`; `inside` rows also need that table open.
    pub fn reveal(&mut self, doc: &DocumentMut, path: &[Part], inside: bool) {
        self.expand_rule_path(doc, path);
        let open = if inside {
            path
        } else {
            &path[..path.len().saturating_sub(1)]
        };
        if open.len() < 2 {
            return;
        }
        if let Some(name) = proxy_group_name(open) {
            if !self.form.expanded_proxy_groups.iter().any(|k| k == name) {
                self.form.expanded_proxy_groups.push(name.into());
            }
        }
        if let Some(name) = rule_set_name(open) {
            if !self.form.expanded_rule_sets.iter().any(|k| k == name) {
                self.form.expanded_rule_sets.push(name.into());
            }
        }
        if let Some(index) = node_index(open) {
            self.expand_node(index);
        }
    }
    /// Copies the selected node or rule right below itself.
    pub fn duplicate(&mut self) -> Result<()> {
        let mut doc = self.document()?;
        let path = self
            .visible_rows(&doc)
            .get(self.form.selected)
            .map(FlatRow::path)
            .unwrap_or_default();
        let (kind, index) = item_index(&path).context(t("Select a node or rule to duplicate"))?;
        let kind = kind.to_owned();
        let array_path = collection_path(&kind);
        let array = collection_mut(&mut doc, &array_path)?;
        let mut tables: Vec<Table> = array.iter().cloned().collect();
        let mut copy = tables[index].clone();
        if kind == "outbounds" {
            let base = copy.get("tag").and_then(Item::as_str).unwrap_or("edge");
            let base = base.to_owned();
            let targets = proxy_targets(&doc);
            let tag = (2..)
                .map(|n| format!("{base}-{n}"))
                .find(|tag| !targets.contains(tag) && !self.other_node_tags.contains(tag))
                .unwrap();
            copy["tag"] = value(tag);
        }
        tables.insert(index + 1, copy);
        *collection_mut(&mut doc, &array_path)? = tables.into_iter().collect();
        if kind == "outbounds" {
            for expanded in &mut self.form.expanded_nodes {
                if *expanded > index {
                    *expanded += 1;
                }
            }
        }
        self.update(doc);
        let doc = self.document()?;
        self.focus_item(&doc, &kind, index + 1);
        self.notice = Some(t("Duplicated · u / Ctrl-Z undo").into());
        Ok(())
    }
    /// Opens the next field of the guided entry that is required or still holds a template value.
    pub fn guide_next(&mut self) -> Result<()> {
        let Some(root) = self.form.guide.clone() else {
            return Ok(());
        };
        let doc = self.document()?;
        let rows = self.visible_rows(&doc);
        let next = rows
            .iter()
            .enumerate()
            .skip(self.form.selected + 1)
            .find(|(_, row)| match row {
                FlatRow::Field { path, spec, .. }
                    if path.starts_with(&root) && !matches!(spec.kind, Type::Boolean) =>
                {
                    let current = table_at(doc.as_table(), path)
                        .and_then(|t| t.get(&spec.key))
                        .map(scalar);
                    matches!(spec.key.as_str(), "tag" | "port" | "action")
                        || (last_key(&root) == Some("rules") && spec.key == "value")
                        || current
                            .as_deref()
                            .is_some_and(|v| PLACEHOLDERS.contains(&v))
                        || (spec.required && current.is_none())
                }
                _ => false,
            })
            .map(|(at, _)| at);
        match next {
            Some(at) => {
                self.form.selected = at;
                self.enter(false)?;
            }
            None => {
                self.form.guide = None;
                self.notice = Some(t("All template values replaced · Ctrl-S save").into());
            }
        }
        Ok(())
    }
    pub fn confirm_delete(&mut self) -> Result<()> {
        let Mode::Delete { key: field, index } = self.form.mode.clone() else {
            return Ok(());
        };
        let (field, index) = (field.as_ref(), index.as_ref());
        let mut doc = self.document()?;
        if let Some(index) = index {
            if self.form.path == vec![Part::Key("outbounds".into())] {
                if let Some(tag) = collection(&doc, &self.form.path)
                    .and_then(|a| a.get(*index))
                    .and_then(|node| node.get("tag"))
                    .and_then(Item::as_str)
                {
                    anyhow::ensure!(!proxy_references(&doc, tag), t("Proxy target is referenced; change its groups or default before deleting"));
                }
            }
            collection_mut(&mut doc, &self.form.path)?.remove(*index);
            if self.form.path == vec![Part::Key("outbounds".into())] {
                let removed = *index;
                self.form.expanded_nodes = self
                    .form
                    .expanded_nodes
                    .iter()
                    .filter_map(|i| {
                        if *i == removed {
                            None
                        } else {
                            Some(if *i > removed { *i - 1 } else { *i })
                        }
                    })
                    .collect();
            }
        } else if let Some(field) = field {
            if self.form.path == vec![Part::Key("proxy_groups".into())] {
                anyhow::ensure!(
                    !proxy_references(&doc, field),
                    t("Proxy target is referenced; change its groups or default before deleting")
                );
            }
            if self.form.path == vec![Part::Key("rule_sets".into())] {
                anyhow::ensure!(
                    rule_set_references(&doc, Some(field)) == 0,
                    t("Rule set is referenced; change its rules before deleting")
                );
            } else if self.form.path.is_empty() && field == "rule_sets" {
                anyhow::ensure!(
                    rule_set_references(&doc, None) == 0,
                    t("Rule set is referenced; change its rules before deleting")
                );
            }
            if table_at(doc.as_table(), &self.form.path)
                .and_then(|t| t.get(field))
                .is_some()
            {
                table_at_mut(doc.as_table_mut(), &self.form.path)?.remove(field);
            }
        }
        self.update(doc);
        self.cancel_input();
        self.form.selected = self
            .form
            .selected
            .min(self.visible_rows(&self.document()?).len().saturating_sub(1));
        self.notice = Some(t("Deleted · u / Ctrl-Z undo").into());
        Ok(())
    }
    pub fn append(&mut self, table: Table) -> Result<()> {
        self.insert_entry(table, None)
    }
    fn insert_entry(&mut self, mut table: Table, before: Option<usize>) -> Result<()> {
        let mut doc = self.document()?;
        let other_tags = self.other_node_tags.clone();
        let array = collection_mut(&mut doc, &self.form.path)?;
        if last_key(&self.form.path) == Some("outbounds") {
            let mut n = array.len() + 1;
            while array.iter().any(|t| {
                t.get("tag").and_then(Item::as_str) == Some(format!("edge-{n}").as_str())
            }) || other_tags.iter().any(|tag| tag == &format!("edge-{n}"))
            {
                n += 1;
            }
            table["tag"] = value(format!("edge-{n}"));
        }
        let index = before.unwrap_or(array.len());
        if index == array.len() {
            array.push(table);
        } else {
            let mut tables: Vec<_> = std::mem::take(array).into_iter().collect();
            tables.insert(index, table);
            *array = tables.into_iter().collect();
        }
        self.update(doc);
        self.form.mode = Mode::Browse;
        self.form.path.push(Part::Index(index));
        let path = self.form.path.clone();
        let doc = self.document()?;
        self.focus_field(&doc, &path, "kind");
        // Walk through the template values so a new entry needs no manual navigation.
        self.form.guide = Some(path);
        if last_key(&self.form.path) == Some("rules") {
            self.enter(false)
        } else {
            self.guide_next()
        }
    }
    pub fn key(&mut self, key: KeyEvent) -> Result<()> {
        self.notice = None;
        if !matches!(self.form.mode, Mode::Browse) {
            self.form.vim_g = false;
            self.form.vim_z = false;
        }
        match &self.form.mode {
            Mode::Search(_) => self.key_search(key),
            Mode::Browse => self.key_browse(key),
            Mode::Members { .. } => self.key_members(key),
            Mode::Field { .. } => self.key_field(key),
            Mode::Header(_) => self.key_header(key),
            Mode::NewOutbound(_) => self.key_picker(key),
            Mode::Delete { .. } => self.key_delete(key),
        }
    }
    pub fn key_search(&mut self, key: KeyEvent) -> Result<()> {
        if let Mode::Search(input) = &mut self.form.mode {
            match key.code {
                KeyCode::Esc => self.cancel_input(),
                KeyCode::Enter => {
                    let query = input.text.trim().to_owned();
                    self.cancel_input();
                    if !query.is_empty() {
                        self.form.last_search = query.clone();
                        self.search(&query)?;
                    }
                }
                _ => input.key(key),
            }
            return Ok(());
        }
        Ok(())
    }
    pub fn key_members(&mut self, key: KeyEvent) -> Result<()> {
        if matches!(self.form.mode, Mode::Members { .. }) {
            let dynamic =
                table_at(self.document()?.as_table(), &self.form.path).is_some_and(|group| {
                    ["include_all", "include_all_groups"]
                        .iter()
                        .any(|key| group.get(key).and_then(Item::as_bool) == Some(true))
                }) || (self.scope == EditorScope::Nodes
                    && self
                        .document()
                        .is_ok_and(|d| d.get("subscription").is_some()));
            let mut commit = None;
            if let Mode::Members {
                options,
                chosen,
                cursor,
                find,
            } = &mut self.form.mode
            {
                if let Some(query) = find {
                    // Typing jumps to the first member containing the text; ↑↓ step between matches.
                    let matches = |name: &String, query: &str| {
                        name.to_lowercase().contains(&query.to_lowercase())
                    };
                    match key.code {
                        KeyCode::Enter | KeyCode::Esc => *find = None,
                        KeyCode::Backspace => {
                            query.pop();
                        }
                        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                            query.push(c);
                            if let Some(index) = options.iter().position(|o| matches(o, query)) {
                                *cursor = index;
                            }
                        }
                        KeyCode::Down => {
                            if let Some(index) =
                                (*cursor + 1..options.len()).find(|&i| matches(&options[i], query))
                            {
                                *cursor = index;
                            }
                        }
                        KeyCode::Up => {
                            if let Some(index) =
                                (0..*cursor).rev().find(|&i| matches(&options[i], query))
                            {
                                *cursor = index;
                            }
                        }
                        _ => {}
                    }
                    return Ok(());
                }
                match key.code {
                    KeyCode::Char('/') => *find = Some(String::new()),
                    KeyCode::Esc => {
                        self.cancel_input();
                        return Ok(());
                    }
                    KeyCode::Up | KeyCode::Down if key.modifiers.contains(KeyModifiers::SHIFT) => {
                        if let Some(index) = options
                            .get(*cursor)
                            .and_then(|name| chosen.iter().position(|v| v == name))
                        {
                            let next = if key.code == KeyCode::Up {
                                index.saturating_sub(1)
                            } else {
                                (index + 1).min(chosen.len() - 1)
                            };
                            chosen.swap(index, next);
                        }
                    }
                    KeyCode::Down => *cursor = (*cursor + 1).min(options.len().saturating_sub(1)),
                    KeyCode::Char('j') if key.modifiers.is_empty() => {
                        *cursor = (*cursor + 1).min(options.len().saturating_sub(1))
                    }
                    KeyCode::Up => *cursor = cursor.saturating_sub(1),
                    KeyCode::Char('k') if key.modifiers.is_empty() => {
                        *cursor = cursor.saturating_sub(1)
                    }
                    KeyCode::Char(' ') => {
                        if let Some(name) = options.get(*cursor) {
                            if chosen.contains(name) {
                                chosen.retain(|m| m != name);
                            } else {
                                chosen.push(name.clone());
                            }
                        }
                    }
                    KeyCode::Enter => {
                        anyhow::ensure!(
                            !chosen.is_empty() || dynamic,
                            t("Choose at least one group member")
                        );
                        commit = Some(chosen.clone());
                    }
                    _ => {}
                }
            }
            if let Some(chosen) = commit {
                self.set_members(chosen)?;
            }
            return Ok(());
        }
        Ok(())
    }
    pub fn key_field(&mut self, key: KeyEvent) -> Result<()> {
        if matches!(self.form.mode, Mode::Field { .. }) {
            if key.code == KeyCode::Esc {
                self.cancel_input();
                return Ok(());
            }
            if key.code == KeyCode::Enter {
                if let Err(err) = self.commit_field() {
                    let message = format!("{err:#}");
                    if let Mode::Field { error, .. } = &mut self.form.mode {
                        *error = Some(message);
                    }
                    return Ok(());
                }
                return self.guide_next();
            }
            if key.code != KeyCode::F(2) {
                if let Mode::Field { error, .. } = &mut self.form.mode {
                    *error = None;
                }
            }
            let doc = self.document()?;
            if matches!(
                key.code,
                KeyCode::Up | KeyCode::Down | KeyCode::Tab | KeyCode::BackTab
            ) {
                let Mode::Field {
                    key: field, input, ..
                } = &self.form.mode
                else {
                    unreachable!()
                };
                if let Some(values) = self.suggestions(&doc, field, input) {
                    if !values.is_empty() {
                        let selected = input.candidate.as_ref().unwrap_or(&input.text);
                        let at = values.iter().position(|value| value == selected);
                        let backward = matches!(key.code, KeyCode::Up | KeyCode::BackTab);
                        let next = if key.code == KeyCode::Tab {
                            at.unwrap_or(0)
                        } else if backward {
                            at.map_or(values.len() - 1, |at| {
                                (at + values.len() - 1) % values.len()
                            })
                        } else {
                            at.map_or(0, |at| (at + 1) % values.len())
                        };
                        let Mode::Field { input, .. } = &mut self.form.mode else {
                            unreachable!()
                        };
                        if key.code == KeyCode::Tab {
                            *input = TextInput::new(values[next].clone());
                            input.replace = false;
                        } else {
                            input.candidate = Some(values[next].clone());
                        }
                    }
                    return Ok(());
                }
            }
            let Mode::Field { reveal, .. } = &mut self.form.mode else {
                unreachable!()
            };
            if key.code == KeyCode::F(2) {
                *reveal = !*reveal;
                return Ok(());
            }
            let Mode::Field { input, .. } = &mut self.form.mode else {
                unreachable!()
            };
            input.key(key);
            return Ok(());
        }
        Ok(())
    }
    pub fn key_header(&mut self, key: KeyEvent) -> Result<()> {
        if let Mode::Header(input) = &mut self.form.mode {
            match key.code {
                KeyCode::Esc => self.cancel_input(),
                KeyCode::Enter => {
                    self.commit_header()?;
                }
                _ => input.key(key),
            }
            return Ok(());
        }
        Ok(())
    }
    pub fn key_picker(&mut self, key: KeyEvent) -> Result<()> {
        if let Mode::NewOutbound(selected) = &mut self.form.mode {
            match key.code {
                KeyCode::Esc => self.cancel_input(),
                KeyCode::Up | KeyCode::Char('k') => *selected = selected.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    *selected = (*selected + 1).min(OUTBOUND_KINDS.len() - 1)
                }
                KeyCode::Enter => {
                    let selected = *selected;
                    self.create_outbound(selected)?;
                }
                _ => {}
            }
            return Ok(());
        }
        Ok(())
    }
    pub fn key_delete(&mut self, key: KeyEvent) -> Result<()> {
        // Only drafts saved by older versions still sit in this confirmation.
        if matches!(self.form.mode, Mode::Delete { .. }) {
            match key.code {
                KeyCode::Esc | KeyCode::Char('n') => self.cancel_input(),
                KeyCode::Char('y') | KeyCode::Enter => self.confirm_delete()?,
                _ => {}
            }
            return Ok(());
        }
        Ok(())
    }
    /// Open the existing search interaction without depending on a keyboard binding.
    pub fn begin_search(&mut self) {
        match &mut self.form.mode {
            Mode::Browse => {
                let mut input = TextInput::new(self.form.last_search.clone());
                input.replace = true;
                self.form.mode = Mode::Search(input);
            }
            Mode::Members { find, .. } => *find = Some(String::new()),
            _ => {}
        }
    }

    pub fn key_browse(&mut self, key: KeyEvent) -> Result<()> {
        if matches!(self.form.mode, Mode::Browse) {
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            let mut code = key.code;
            if std::mem::take(&mut self.form.vim_z) {
                self.form.vim_g = false;
                if key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                {
                    return Ok(());
                }
                match code {
                    KeyCode::Char('M') => {
                        self.form.expanded_collections.clear();
                        self.form.expanded_rule_groups.clear();
                        self.form.expanded_rule_sets.clear();
                        self.form.expanded_proxy_groups.clear();
                        self.form.expanded_nodes.clear();
                        self.form.selected = 0;
                        return Ok(());
                    }
                    KeyCode::Char('R') => {
                        let doc = self.document()?;
                        self.expand_all(&doc);
                        return Ok(());
                    }
                    KeyCode::Char('c') => code = KeyCode::Left,
                    KeyCode::Char('o') => code = KeyCode::Right,
                    _ => return Ok(()),
                }
            } else if code == KeyCode::Char('z') && key.modifiers.is_empty() {
                self.form.vim_g = false;
                self.form.vim_z = true;
                return Ok(());
            } else if code == KeyCode::Char('g') && key.modifiers.is_empty() {
                if std::mem::take(&mut self.form.vim_g) {
                    code = KeyCode::Home;
                } else {
                    self.form.vim_g = true;
                    return Ok(());
                }
            } else {
                self.form.vim_g = false;
                match code {
                    KeyCode::Char('z') if ctrl => return self.restore(false),
                    KeyCode::Char('u') if key.modifiers.is_empty() => return self.restore(false),
                    KeyCode::Char('y') if ctrl => return self.restore(true),
                    KeyCode::Char('y') if key.modifiers.is_empty() => return self.duplicate(),
                    KeyCode::Char('/') => {
                        let mut input = TextInput::new(self.form.last_search.clone());
                        input.replace = true;
                        self.form.mode = Mode::Search(input);
                        return Ok(());
                    }
                    KeyCode::Char(' ') => {
                        let doc = self.document()?;
                        let boolean = matches!(self.visible_rows(&doc).get(self.form.selected), Some(FlatRow::Field { spec, .. }) if matches!(spec.kind, Type::Boolean));
                        if boolean {
                            return self.enter(false);
                        }
                        return Ok(());
                    }
                    KeyCode::Char('j') if key.modifiers.is_empty() => code = KeyCode::Down,
                    KeyCode::Char('k') if key.modifiers.is_empty() => code = KeyCode::Up,
                    KeyCode::Char('h') if key.modifiers.is_empty() => code = KeyCode::Left,
                    KeyCode::Char('l') if key.modifiers.is_empty() => code = KeyCode::Right,
                    KeyCode::Char('G') => code = KeyCode::End,
                    KeyCode::Char('K') | KeyCode::Char('J') => {
                        return self.move_selected(code == KeyCode::Char('J'));
                    }
                    KeyCode::Char('d') if ctrl => code = KeyCode::PageDown,
                    KeyCode::Char('u') if ctrl => code = KeyCode::PageUp,
                    _ => {}
                }
            }
            let doc = self.document()?;
            let rows = self.visible_rows(&doc);
            let selected = rows.get(self.form.selected).cloned();
            match code {
                KeyCode::Up => self.form.selected = self.form.selected.saturating_sub(1),
                KeyCode::Down => {
                    self.form.selected = (self.form.selected + 1).min(rows.len().saturating_sub(1))
                }
                KeyCode::Char('r') => {
                    self.rename_selected()?;
                }
                KeyCode::Char('e') => {
                    self.toggle_rule_set()?;
                }
                KeyCode::PageUp => self.form.selected = self.form.selected.saturating_sub(10),
                KeyCode::PageDown => {
                    self.form.selected = (self.form.selected + 10).min(rows.len().saturating_sub(1))
                }
                KeyCode::Home | KeyCode::End => {
                    let path = selected.as_ref().map(FlatRow::path).unwrap_or_default();
                    if let (true, Some(("rules", cursor))) = (ctrl, item_index(&path)) {
                        let boundary = if code == KeyCode::Home {
                            0
                        } else {
                            collection(&doc, &collection_path("rules"))
                                .map_or(0, |rules| rules.len())
                        };
                        self.move_rules(doc, cursor, RuleMove::Before(boundary))?;
                    } else {
                        self.form.selected = if code == KeyCode::Home {
                            0
                        } else {
                            rows.len().saturating_sub(1)
                        };
                    }
                }
                KeyCode::Enter | KeyCode::Right => self.enter(code == KeyCode::Right)?,
                KeyCode::Left => {
                    if let Some(row) = &selected {
                        self.collapse_selection(&doc, row);
                    }
                }
                KeyCode::Esc => {
                    if let Some(row) = &selected {
                        // Back leaves a rule's fields before its group; Left/h remains
                        // the explicit collapse command and folds the group immediately.
                        let path = row.path();
                        if let Some(("rules", index)) =
                            item_index(&path).filter(|_| !matches!(row, FlatRow::Rule { .. }))
                        {
                            self.focus_item(&doc, "rules", index);
                        } else {
                            self.collapse_selection(&doc, row);
                        }
                    }
                }
                KeyCode::Char('n') => {
                    self.new_entry()?;
                }
                KeyCode::Char('d') => {
                    self.delete_selected()?;
                }
                KeyCode::Char('v') | KeyCode::Char('V') => {
                    self.mark_selected(code == KeyCode::Char('V'))?;
                }
                KeyCode::Char('m') if !self.form.marked_rules.is_empty() => {
                    let path = selected.as_ref().map(FlatRow::path).unwrap_or_default();
                    if let Some(("rules", target)) = item_index(&path) {
                        if !self.form.marked_rules.contains(&target) {
                            self.move_rules(doc, target, RuleMove::Before(target))?;
                        }
                    }
                }
                _ => {}
            }
            return Ok(());
        }
        Ok(())
    }
    pub fn move_marked_rules(&mut self, target: Option<usize>, down: bool) -> Result<()> {
        let Some(&first) = self.form.marked_rules.iter().min() else {
            return Ok(());
        };
        let movement = match target {
            Some(index) if self.form.marked_rules.contains(&index) => return Ok(()),
            Some(index) => RuleMove::Before(index),
            None if down => RuleMove::Down,
            None => RuleMove::Up,
        };
        self.move_rules(self.document()?, first, movement)
    }
    /// Reorder by original indices so non-adjacent selections keep their relative order.
    fn move_rules(
        &mut self,
        mut doc: DocumentMut,
        cursor: usize,
        movement: RuleMove,
    ) -> Result<()> {
        let array = collection_mut(&mut doc, &[Part::Key("rules".into())])?;
        let multi = !self.form.marked_rules.is_empty();
        let mut picked = vec![false; array.len()];
        if multi {
            for &index in &self.form.marked_rules {
                if let Some(mark) = picked.get_mut(index) {
                    *mark = true;
                }
            }
        } else {
            picked[cursor] = true;
        }
        let mut order: Vec<usize> = (0..array.len()).collect();
        match movement {
            RuleMove::Before(target) => {
                let selected: Vec<_> = order.iter().copied().filter(|&i| picked[i]).collect();
                order.retain(|&i| !picked[i]);
                let at = order.partition_point(|&i| i < target);
                order.splice(at..at, selected);
            }
            RuleMove::Down => {
                for i in (0..order.len().saturating_sub(1)).rev() {
                    if picked[order[i]] && !picked[order[i + 1]] {
                        order.swap(i, i + 1);
                    }
                }
            }
            RuleMove::Up => {
                for i in 1..order.len() {
                    if picked[order[i]] && !picked[order[i - 1]] {
                        order.swap(i, i - 1);
                    }
                }
            }
        }
        if order.iter().copied().eq(0..array.len()) {
            return Ok(());
        }
        let next: Vec<_> = order
            .iter()
            .enumerate()
            .filter_map(|(i, &old)| picked[old].then_some(i))
            .collect();
        let focus = if picked.get(cursor) == Some(&true) {
            order.iter().position(|&old| old == cursor).unwrap()
        } else {
            next[0]
        };
        *array = order
            .into_iter()
            .map(|old| std::mem::take(array.get_mut(old).unwrap()))
            .collect();
        self.focus_item(&doc, "rules", focus);
        self.update(doc);
        if multi {
            self.form.marked_rules = next;
        }
        Ok(())
    }
    /// Indentation level of a row; replaces the old "Rule 3 / " style label prefixes.
    pub fn depth(row: &FlatRow) -> usize {
        let depth = match row {
            FlatRow::Field { path, .. } => {
                path.len() + usize::from(path.starts_with(&[Part::Key("rules".into())]))
            }
            FlatRow::Section { path, .. } => path.len().saturating_sub(1),
            FlatRow::Info { path, .. } | FlatRow::AddHeader { path } => path.len(),
            FlatRow::Collection { path, .. } => path.len().saturating_sub(1),
            FlatRow::Node { .. }
            | FlatRow::UpdateSubscriptions
            | FlatRow::MigrateSubscriptions
            | FlatRow::SplitInlineNodes => 1,
            FlatRow::RuleGroup { .. } => 1,
            FlatRow::Rule { .. } => 2,
        };
        depth.min(6)
    }
    /// Browse-time hints that say nothing once a field is already open.
    pub fn generic_help(help: &str) -> bool {
        [
            "Enter / Space toggle · d reset to default",
            "Enter edit · required",
            "Enter edit · d reset to default",
        ]
        .iter()
        .any(|generic| t(generic) == help)
    }
    pub fn hint(&self, row: Option<&FlatRow>) -> String {
        if !self.form.marked_nodes.is_empty() {
            return format!(
                "{} · {}",
                self.form.marked_nodes.len(),
                t("nodes selected · v toggle · V all/clear · F2 export")
            );
        }
        if !self.form.marked_rules.is_empty() {
            return format!(
                "{} · {}",
                self.form.marked_rules.len(),
                t("selected · v toggle · V all/clear · K/J move · m move before cursor")
            );
        }
        if self.form.guide.is_some() {
            return t("Filling new entry · Enter next field · Esc stop").into();
        }
        match row {
            Some(row)
                if proxy_group_name(&row.path()).is_some()
                    || row.path() == vec![Part::Key("proxy_groups".into())] =>
            {
                t("Enter edit/fold · n new group · r rename · d delete").into()
            }
            Some(FlatRow::RuleGroup { .. }) => t("Enter fold · n insert before group").into(),
            Some(FlatRow::Collection { .. }) => t("Enter / ←→ fold · n add").into(),
            Some(row) if rule_set_name(&row.path()).is_some() => {
                t("Enter expand/collapse · r rename · e enable/disable · d delete").into()
            }
            Some(FlatRow::Field { spec, .. }) => spec.help.clone(),
            Some(FlatRow::Node { .. }) => {
                t("Enter fold · v select · V all/clear · y duplicate · d delete · K/J move").into()
            }
            Some(FlatRow::Rule { .. }) => {
                t("n insert before · v/V mark · K/J move · Ctrl-Home/End first/last").into()
            }
            Some(FlatRow::Section { path, .. }) if last_key(path) == Some("tls") => {
                t("Enter 启用/关闭 TLS；字段始终平铺；d 删除本分组参数").into()
            }
            Some(FlatRow::Section { path, .. })
                if self.scope == EditorScope::Nodes
                    && path == &vec![Part::Key("subscription".into())] =>
            {
                t("Enter / n configure subscription · d remove subscription").into()
            }
            Some(FlatRow::UpdateSubscriptions) => {
                t("Enter / Ctrl-R update subscriptions").into()
            }
            Some(FlatRow::MigrateSubscriptions) => {
                t("Enter migrate [subscriptions] into standalone .nodes.toml files via SaveBundle")
                    .into()
            }
            Some(FlatRow::SplitInlineNodes) => {
                t("Enter split inline outbounds to <name>.nodes.toml via SaveBundle").into()
            }
            Some(FlatRow::AddHeader { path }) => t(if last_key(path) == Some("process_bindings") {
                "添加应用绑定"
            } else if last_key(path) == Some("subscriptions") {
                "Enter add subscription · n add · d remove · Ctrl-S save and update"
            } else {
                "Enter 新增请求头；已有请求头直接在上方修改"
            })
            .into(),
            _ => t("Enter edit · n add").into(),
        }
    }
    /// Highlighting style for a field; rule values follow the rule's kind.
    pub fn flavor(
        spec: &Spec,
        table: Option<&dyn TableLike>,
    ) -> crate::app::editor::highlight::Flavor {
        let kind = table.and_then(|t| t.get("kind")).and_then(Item::as_str);
        crate::app::editor::highlight::flavor(
            &spec.key,
            matches!(spec.kind, Type::Number(..)),
            kind,
        )
    }
    pub fn interface_names(&self) -> Result<Vec<String>> {
        let doc = self.document()?;
        let exclude = doc
            .get("tun")
            .and_then(Item::as_table_like)
            .and_then(|table| table.get("name"))
            .and_then(Item::as_str);
        astra_platform::client_os::network_interfaces::names(exclude)
            .context(t("Could not list local network adapters"))
    }
}

#[cfg(test)]
#[path = "../test/editor_test.rs"]
mod tests;

mod actions;
