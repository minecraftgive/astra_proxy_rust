use astra_model::CoreKind as Kind;
fn t(source: &str) -> &str {
    source
}
use anyhow::{ensure, Context, Result};
use std::{
    io::Read,
    path::{Path, PathBuf},
};

const LIMIT: usize = 480 * 1024;

/// Terminals paste dropped paths, commonly wrapped in quotes. No shell is run.
pub fn path(input: &str, directory: &Path) -> Result<PathBuf> {
    let input = input.trim();
    let input = input.strip_prefix("& ").unwrap_or(input).trim();
    let input = if input.len() >= 2
        && ((input.starts_with('"') && input.ends_with('"'))
            || (input.starts_with('\'') && input.ends_with('\'')))
    {
        &input[1..input.len().saturating_sub(1)]
    } else {
        input
    };
    ensure!(
        !input.is_empty() && !input.contains(['\n', '\r', '\0']),
        t("Choose one TOML or YAML file")
    );
    let path = PathBuf::from(input);
    Ok(if path.is_absolute() {
        path
    } else {
        directory.join(path)
    })
}

pub struct Imported {
    pub text: String,
    pub warnings: Vec<String>,
}

pub fn links(input: &str, kind: Kind, current: &str) -> Result<Imported> {
    ensure!(
        kind == Kind::Core,
        t("Configuration does not match this core")
    );
    ensure!(input.len() <= LIMIT, t("Configuration exceeds 480 KiB"));
    let converted = astra_convert::share::convert_links(input, &Default::default())?;
    let imported: toml_edit::DocumentMut = converted.core.parse()?;
    let mut imported = append_nodes(imported, current)?;
    imported.warnings = converted.warnings;
    Ok(imported)
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub enum MergeMode {
    Append,
    Replace,
    Overwrite(usize),
}

/// An import preview containing only node tables, in source order. It is safe
/// to retain this snapshot while the user chooses nodes: applying the selection
/// never reopens the source files or imports their unrelated configuration.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct NodeImport {
    pub text: String,
    pub tags: Vec<String>,
    pub warnings: Vec<String>,
}

/// Parse pasted TOML, YAML, share links, or one or more dropped file paths.
/// Duplicate names remain selectable; conflicts are checked only when applying
/// the chosen rows to the current draft.
pub fn node_candidates_at(input: &str, directory: &Path) -> Result<NodeImport> {
    ensure!(input.len() <= LIMIT, t("Configuration exceeds 480 KiB"));
    ensure!(!input.contains('\0'), t("Invalid configuration"));
    let paths = node_input_paths(input, directory)?;
    let mut incoming = toml_edit::ArrayOfTables::new();
    let mut tags = Vec::new();
    let mut warnings = Vec::new();
    let mut input_size = 0;
    let mut output_size = 0;
    let mut warning_size = 0;
    let count = paths.as_ref().map_or(1, Vec::len);
    for index in 0..count {
        let (source, base) = match &paths {
            Some(paths) => {
                read_file(&paths[index]).with_context(|| format!("Import source {}", index + 1))?
            }
            None => (input.to_owned(), directory.to_owned()),
        };
        input_size += source.len();
        ensure!(input_size <= LIMIT, t("Configuration exceeds 480 KiB"));
        let (mut doc, converted_warnings) =
            node_source(&source, &base).with_context(|| format!("Import source {}", index + 1))?;
        normalize_collection(&mut doc, "outbounds")?;
        let nodes = doc
            .get("outbounds")
            .and_then(toml_edit::Item::as_array_of_tables)
            .filter(|nodes| !nodes.is_empty())
            .context(t("No imported nodes"))?;
        let mut source_nodes = toml_edit::DocumentMut::new();
        source_nodes["outbounds"] = toml_edit::Item::ArrayOfTables(nodes.clone());
        crate::edit::position_tables(source_nodes.as_table_mut(), &mut 0);
        output_size += source_nodes.to_string().len();
        warning_size += converted_warnings.iter().map(String::len).sum::<usize>();
        ensure!(
            output_size <= LIMIT && warning_size <= LIMIT,
            t("Configuration exceeds 480 KiB")
        );
        for node in nodes {
            let tag = node
                .get("tag")
                .and_then(toml_edit::Item::as_str)
                .context(t("Missing tag"))?;
            tags.push(tag.to_owned());
            incoming.push(node.clone());
        }
        warnings.extend(converted_warnings);
    }
    let mut doc = toml_edit::DocumentMut::new();
    doc["outbounds"] = toml_edit::Item::ArrayOfTables(incoming);
    crate::edit::position_tables(doc.as_table_mut(), &mut 0);
    let text = finish_document(doc)?.text;
    Ok(NodeImport {
        text,
        tags,
        warnings,
    })
}

/// Apply selected preview rows in their original order, retaining the usual
/// duplicate-name and overwrite checks. A conflicting unselected node has no
/// effect on this merge.
pub fn merge_selected_nodes(
    current: &str,
    candidates: &NodeImport,
    selected: &[usize],
    mode: MergeMode,
) -> Result<Imported> {
    ensure!(
        current.len() <= LIMIT && candidates.text.len() <= LIMIT,
        t("Configuration exceeds 480 KiB")
    );
    ensure!(
        candidates.warnings.iter().map(String::len).sum::<usize>() <= LIMIT,
        t("Configuration exceeds 480 KiB")
    );
    ensure!(!selected.is_empty(), t("Select at least one node"));
    let mut source: toml_edit::DocumentMut = candidates
        .text
        .parse()
        .context(t("Invalid configuration"))?;
    normalize_collection(&mut source, "outbounds")?;
    let nodes = source
        .get("outbounds")
        .and_then(toml_edit::Item::as_array_of_tables)
        .context(t("No imported nodes"))?;
    ensure!(
        nodes.len() == candidates.tags.len()
            && nodes.iter().zip(&candidates.tags).all(|(node, tag)| node
                .get("tag")
                .and_then(toml_edit::Item::as_str)
                == Some(tag.as_str())),
        t("Imported nodes changed; review again")
    );
    ensure!(selected.len() <= nodes.len(), t("Invalid node selection"));
    let mut indices = std::collections::BTreeSet::new();
    for &index in selected {
        ensure!(
            index < nodes.len() && indices.insert(index),
            t("Invalid node selection")
        );
    }
    let mut incoming = toml_edit::DocumentMut::new();
    incoming["outbounds"] = toml_edit::Item::ArrayOfTables(
        indices
            .into_iter()
            .map(|index| nodes.get(index).unwrap().clone())
            .collect(),
    );
    crate::edit::position_tables(incoming.as_table_mut(), &mut 0);
    let mut imported = merge_document(incoming, current, MergeTarget::Outbounds, mode)?;
    imported.warnings = candidates.warnings.clone();
    Ok(imported)
}

fn node_source(source: &str, base: &Path) -> Result<(toml_edit::DocumentMut, Vec<String>)> {
    let source = source.trim_start_matches('\u{feff}');
    ensure!(!source.trim().is_empty(), t("No imported nodes"));
    let converted = if astra_convert::share::is_share(source) {
        astra_convert::share::convert_links(source, &Default::default())?
    } else if let Ok(doc) = source.parse() {
        return Ok((doc, Vec::new()));
    } else {
        astra_convert::convert(
            source,
            &astra_convert::Options {
                base_dir: base.to_owned(),
                strict_rules: true,
                ..Default::default()
            },
        )
        .context(t("Invalid configuration"))?
    };
    ensure!(
        converted.core.len() <= LIMIT,
        t("Configuration exceeds 480 KiB")
    );
    Ok((converted.core.parse()?, converted.warnings))
}

/// Prefer a single existing path so an unquoted filename containing spaces is
/// never split. Otherwise recognize lists by at least one existing member;
/// missing or unreadable members then fail the entire import.
fn node_input_paths(input: &str, directory: &Path) -> Result<Option<Vec<PathBuf>>> {
    if let Ok(single) = path(input, directory) {
        if single.is_file() {
            return Ok(Some(vec![single]));
        }
    }
    let source = input.trim_start_matches('\u{feff}');
    if astra_convert::share::is_share(source) || source.parse::<toml_edit::DocumentMut>().is_ok() {
        return Ok(None);
    }
    // Quoted YAML keys are not path quotes. If tokenization does not fit a
    // path list, let the configuration parser report/accept the actual input.
    let Ok(tokens) = dropped_paths(input) else {
        return Ok(None);
    };
    let paths: Vec<_> = tokens
        .into_iter()
        .map(|token| {
            let path = PathBuf::from(token);
            if path.is_absolute() {
                path
            } else {
                directory.join(path)
            }
        })
        .collect();
    Ok(paths.iter().any(|path| path.is_file()).then_some(paths))
}

/// Tokenize terminal-dropped paths without interpreting escapes, expansion,
/// command separators, or any other shell syntax. Backslashes remain literal.
fn dropped_paths(input: &str) -> Result<Vec<String>> {
    let input = input.trim().strip_prefix("& ").unwrap_or(input.trim());
    let mut chars = input.chars().peekable();
    let mut paths = Vec::new();
    while let Some(c) = chars.next() {
        if c.is_whitespace() {
            continue;
        }
        let mut path = String::new();
        if c == '\'' || c == '"' {
            let mut closed = false;
            while let Some(next) = chars.next() {
                if next == c {
                    // PowerShell escapes a quote inside a single-quoted path
                    // by doubling it; this still never evaluates shell code.
                    if c == '\'' && chars.peek() == Some(&c) {
                        chars.next();
                        path.push(c);
                    } else {
                        closed = true;
                        break;
                    }
                } else {
                    path.push(next);
                }
            }
            ensure!(
                closed && chars.peek().is_none_or(|c| c.is_whitespace()),
                t("Invalid dropped file paths")
            );
        } else {
            path.push(c);
            while chars.peek().is_some_and(|c| !c.is_whitespace()) {
                path.push(chars.next().unwrap());
            }
        }
        ensure!(!path.is_empty(), t("Invalid dropped file paths"));
        paths.push(path);
    }
    Ok(paths)
}

/// An input accepted by [`load_node`] and [`load_rules`].
///
/// Strings are treated as pasted native TOML (or a share link), unless they
/// name an existing file. Paths are read without invoking a shell. The trait
/// is public so UI callers can pass either a text field or a `Path` without
/// converting it first.
pub trait ImportInput {
    fn read_import(&self) -> Result<(String, PathBuf)>;
}

impl ImportInput for &str {
    fn read_import(&self) -> Result<(String, PathBuf)> {
        read_input(self, &std::env::current_dir()?)
    }
}

impl ImportInput for String {
    fn read_import(&self) -> Result<(String, PathBuf)> {
        read_input(self, &std::env::current_dir()?)
    }
}

impl ImportInput for &Path {
    fn read_import(&self) -> Result<(String, PathBuf)> {
        read_file(self)
    }
}

impl ImportInput for PathBuf {
    fn read_import(&self) -> Result<(String, PathBuf)> {
        read_file(self)
    }
}

/// Import one or more native outbounds into the current proxy TOML.
///
/// The input may be a pasted `vless://`/other supported share link, a native
/// `[[outbounds]]` fragment, a complete TOML configuration, or a path to one.
/// Existing draft settings are retained; only `outbounds` is appended.
pub fn load_node<I: ImportInput>(input: I, current: &str) -> Result<Imported> {
    let (source, _) = input.read_import()?;
    load_node_source(&source, current)
}

/// Import rules and rule sets from native TOML into the current rule TOML.
///
/// Both `[[rules]]` fragments and complete rule-core TOML are accepted. Rule
/// set definitions are merged by name and conflicting definitions are rejected.
pub fn load_rules<I: ImportInput>(input: I, current: &str) -> Result<Imported> {
    let (source, _) = input.read_import()?;
    load_rules_source(&source, current)
}

/// String-input variant that resolves relative file names against `directory`.
/// This is useful for a text field backed by the TUI working directory.
pub fn load_node_at(input: &str, directory: &Path, current: &str) -> Result<Imported> {
    let (source, _) = read_input(input, directory)?;
    load_node_source(&source, current)
}

/// String-input variant that resolves relative file names against `directory`.
pub fn load_rules_at(input: &str, directory: &Path, current: &str) -> Result<Imported> {
    let (source, _) = read_input(input, directory)?;
    load_rules_source(&source, current)
}

fn load_node_source(source: &str, current: &str) -> Result<Imported> {
    let source = source.trim_start_matches('\u{feff}');
    ensure!(!source.trim().is_empty(), t("No imported nodes"));
    if astra_convert::share::is_share(source) {
        return links(source, Kind::Core, current);
    }
    ensure!(source.len() <= LIMIT, t("Configuration exceeds 480 KiB"));
    let imported: toml_edit::DocumentMut = source.parse().context(t("Invalid configuration"))?;
    append_nodes(imported, current)
}

fn append_nodes(imported: toml_edit::DocumentMut, current: &str) -> Result<Imported> {
    let mut doc: toml_edit::DocumentMut = current.parse().context(t("Invalid configuration"))?;
    let incoming = imported
        .get("outbounds")
        .and_then(toml_edit::Item::as_array_of_tables)
        .context("No imported nodes")?;
    ensure!(!incoming.is_empty(), "No imported nodes");
    let groups = doc_group_names(current)?;
    let existing = doc
        .entry("outbounds")
        .or_insert(toml_edit::Item::ArrayOfTables(Default::default()))
        .as_array_of_tables_mut()
        .context("Invalid outbounds")?;
    let mut tags = existing
        .iter()
        .filter_map(|node| {
            node.get("tag")
                .and_then(toml_edit::Item::as_str)
                .map(str::to_owned)
        })
        .collect::<std::collections::HashSet<_>>();
    for node in incoming {
        let tag = node
            .get("tag")
            .and_then(toml_edit::Item::as_str)
            .context("Missing tag")?;
        ensure!(
            tags.insert(tag.to_owned()) && groups.iter().all(|name| name != tag),
            t("Proxy target name already exists")
        );
        existing.push(node.clone());
    }
    // Imported tables carry positions from another document. Reassign them so
    // each node's config/TLS/transport tables follow their own array entry.
    crate::edit::position_tables(doc.as_table_mut(), &mut 0);
    finish_document(doc)
}

fn load_rules_source(source: &str, current: &str) -> Result<Imported> {
    let source = source.trim_start_matches('\u{feff}');
    ensure!(!source.trim().is_empty(), t("No imported rules"));
    ensure!(source.len() <= LIMIT, t("Configuration exceeds 480 KiB"));
    let imported: toml_edit::DocumentMut = source.parse().context(t("Invalid configuration"))?;
    append_rules(imported, current)
}

fn append_rules(mut imported: toml_edit::DocumentMut, current: &str) -> Result<Imported> {
    let mut doc: toml_edit::DocumentMut = current.parse().context(t("Invalid configuration"))?;
    ensure!(
        !doc.contains_key("routing"),
        t("Routing configuration uses top-level fields without a [routing] table")
    );
    normalize_rules_in(&mut imported)?;
    normalize_rules_in(&mut doc)?;
    let source_table = imported
        .get("routing")
        .and_then(toml_edit::Item::as_table_like)
        .unwrap_or(imported.as_table());
    let incoming = source_table
        .get("rules")
        .and_then(toml_edit::Item::as_array_of_tables);
    let incoming_sets = source_table
        .get("rule_sets")
        .and_then(toml_edit::Item::as_table_like);
    ensure!(
        incoming.is_some_and(|rules| !rules.is_empty())
            || incoming_sets.is_some_and(|sets| sets.iter().next().is_some()),
        "No imported rules"
    );
    if !doc.contains_key("default_action") {
        doc.insert("default_action", toml_edit::value("direct"));
    }
    if let Some(incoming) = incoming {
        let existing = doc
            .as_table_mut()
            .entry("rules")
            .or_insert(toml_edit::Item::ArrayOfTables(Default::default()))
            .as_array_of_tables_mut()
            .context("Invalid rules")?;
        let identity = |rule: &toml_edit::Table| {
            ["kind", "value", "action"]
                .iter()
                .map(|key| rule.get(key).map(ToString::to_string).unwrap_or_default())
                .collect::<Vec<_>>()
                .join("\u{1f}")
        };
        let mut identities = existing
            .iter()
            .map(identity)
            .collect::<std::collections::HashSet<_>>();
        for rule in incoming {
            let key = identity(rule);
            ensure!(identities.insert(key), "Duplicate rule");
            existing.push(rule.clone());
        }
    }

    if let Some(incoming_sets) = incoming_sets {
        let sets = doc
            .as_table_mut()
            .entry("rule_sets")
            .or_insert(toml_edit::Item::Table(toml_edit::Table::new()))
            .as_table_like_mut()
            .context("Invalid rule_sets")?;
        for (name, incoming_set) in incoming_sets.iter() {
            if let Some(existing_set) = sets.get(name) {
                ensure!(
                    existing_set.to_string() == incoming_set.to_string(),
                    "Rule set name conflicts with existing definition"
                );
            } else {
                sets.insert(name, incoming_set.clone());
            }
        }
    }
    crate::edit::position_tables(doc.as_table_mut(), &mut 0);
    finish_document(doc)
}

fn finish_document(doc: toml_edit::DocumentMut) -> Result<Imported> {
    let text = doc.to_string();
    text.parse::<toml_edit::DocumentMut>()
        .context(t("Invalid configuration"))?;
    ensure!(text.len() <= LIMIT, t("Configuration exceeds 480 KiB"));
    Ok(Imported {
        text,
        warnings: vec![],
    })
}

#[derive(Clone, Copy)]
pub enum MergeTarget {
    Outbounds,
    Rules,
}

pub fn merge_rules_at(
    input: &str,
    directory: &Path,
    current: &str,
    mode: MergeMode,
) -> Result<Imported> {
    merge_at(input, directory, current, MergeTarget::Rules, mode)
}

pub fn rules_into_routing(input: &str, directory: &Path, current: &str) -> Result<Imported> {
    merge_at(
        input,
        directory,
        current,
        MergeTarget::Rules,
        MergeMode::Append,
    )
}

pub fn routing_file_at(
    input: &str,
    directory: &Path,
    current_default: Option<&str>,
) -> Result<Imported> {
    let (source, base, is_yaml_file) = read_routing_input(input, directory)?;
    let source = source.trim_start_matches('\u{feff}');
    ensure!(!source.trim().is_empty(), t("No imported rules"));
    ensure!(source.len() <= LIMIT, t("Configuration exceeds 480 KiB"));
    ensure!(
        !astra_convert::share::is_share(source),
        t("Configuration does not match this core")
    );
    let (toml_text, warnings) = match is_yaml_file {
        Some(true) => {
            let converted = astra_convert::convert(
                source,
                &astra_convert::Options {
                    base_dir: base.to_path_buf(),
                    strict_rules: true,
                    ..Default::default()
                },
            )?;
            (converted.routing, converted.warnings)
        }
        Some(false) => (source.to_owned(), Vec::new()),
        None => {
            if source.parse::<toml_edit::DocumentMut>().is_ok() {
                (source.to_owned(), Vec::new())
            } else {
                let converted = astra_convert::convert(
                    source,
                    &astra_convert::Options {
                        base_dir: base.clone(),
                        strict_rules: true,
                        ..Default::default()
                    },
                )
                .map_err(|_| anyhow::anyhow!(t("Invalid configuration")))?;
                (converted.routing, converted.warnings)
            }
        }
    };
    let mut doc: toml_edit::DocumentMut = toml_text.parse().context(t("Invalid configuration"))?;
    ensure!(
        !doc.contains_key("listeners"),
        t("Configuration does not match this core")
    );
    if let Some(routing) = doc.remove("routing") {
        let mut extracted = toml_edit::DocumentMut::new();
        let table = routing
            .as_table_like()
            .context(t("Invalid configuration"))?;
        for (key, item) in table.iter() {
            extracted.insert(key, item.clone());
        }
        doc = extracted;
    } else {
        for forbidden in [
            "outbounds",
            "proxy_groups",
            "socks5_listen",
            "http_listen",
            "mixed_listen",
            "tun",
            "tproxy",
            "redirect",
            "dns",
            "standalone",
            "standalone_outbound",
            "process_bindings",
            "subscriptions",
        ] {
            ensure!(
                !doc.contains_key(forbidden),
                t("Configuration does not match this core")
            );
        }
        let has_routing_key = [
            "default_action",
            "direct_local",
            "rules",
            "rule_sets",
            "geoip_database",
            "geoip_url",
            "geoip_interval",
            "geosite_database",
            "geosite_url",
            "geosite_interval",
            "socket",
        ]
        .iter()
        .any(|key| doc.contains_key(key));
        ensure!(has_routing_key, t("Configuration does not match this core"));
        for legacy_key in ["socket", "auto_start", "watch_config"] {
            doc.remove(legacy_key);
        }
    }
    normalize_collection(&mut doc, "rules")?;
    rebase_routing_paths(&mut doc, &base);
    if !doc.contains_key("default_action") {
        doc.insert(
            "default_action",
            toml_edit::value(current_default.unwrap_or("direct")),
        );
    }
    crate::edit::position_tables(doc.as_table_mut(), &mut 0);
    let text = doc.to_string();
    ensure!(text.len() <= LIMIT, t("Configuration exceeds 480 KiB"));
    crate::Document::validate_routing_structure(&text)?;
    Ok(Imported { text, warnings })
}

pub fn merge_at(
    input: &str,
    directory: &Path,
    current: &str,
    target: MergeTarget,
    mode: MergeMode,
) -> Result<Imported> {
    let (source, base) = read_input(input, directory)?;
    let source = source.trim_start_matches('\u{feff}');
    let (mut incoming, warnings): (toml_edit::DocumentMut, Vec<String>) =
        if astra_convert::share::is_share(source) {
            ensure!(
                matches!(target, MergeTarget::Outbounds),
                t("Configuration does not match this core")
            );
            let converted = astra_convert::share::convert_links(source, &Default::default())?;
            (converted.core.parse()?, converted.warnings)
        } else if let Ok(doc) = source.parse() {
            (doc, Vec::new())
        } else {
            let converted = astra_convert::convert(
                source,
                &astra_convert::Options {
                    base_dir: base.clone(),
                    strict_rules: true,
                    ..Default::default()
                },
            )
            .map_err(|_| anyhow::anyhow!(t("Invalid configuration")))?;
            let parsed = match target {
                MergeTarget::Outbounds => converted.core.parse()?,
                MergeTarget::Rules => converted.routing.parse()?,
            };
            (parsed, converted.warnings)
        };
    match target {
        MergeTarget::Outbounds => normalize_collection(&mut incoming, "outbounds")?,
        MergeTarget::Rules => {
            normalize_rules_in(&mut incoming)?;
            let sets = if incoming.contains_key("routing") {
                incoming
                    .get_mut("routing")
                    .and_then(toml_edit::Item::as_table_like_mut)
                    .and_then(|r| r.get_mut("rule_sets"))
                    .and_then(toml_edit::Item::as_table_like_mut)
            } else {
                incoming
                    .get_mut("rule_sets")
                    .and_then(toml_edit::Item::as_table_like_mut)
            };
            if let Some(sets) = sets {
                for (_, set) in sets.iter_mut() {
                    if let Some(path) = set.as_table_like_mut().and_then(|s| s.get_mut("path")) {
                        rebase(path, &base);
                    }
                }
            }
        }
    }
    let mut imported = merge_document(incoming, current, target, mode)?;
    imported.warnings = warnings;
    Ok(imported)
}

fn merge_document(
    incoming: toml_edit::DocumentMut,
    current: &str,
    target: MergeTarget,
    mode: MergeMode,
) -> Result<Imported> {
    let mut doc: toml_edit::DocumentMut = current.parse()?;
    let mut position = None;
    match target {
        MergeTarget::Outbounds => {
            normalize_collection(&mut doc, "outbounds")?;
            match mode {
                MergeMode::Append => {}
                MergeMode::Replace => {
                    doc.remove("outbounds");
                }
                MergeMode::Overwrite(index) => {
                    ensure!(
                        incoming
                            .get("outbounds")
                            .and_then(toml_edit::Item::as_array_of_tables)
                            .is_some_and(|a| a.len() == 1),
                        t("Choose exactly one imported item")
                    );
                    let array = doc
                        .get_mut("outbounds")
                        .and_then(toml_edit::Item::as_array_of_tables_mut)
                        .context(t("Select an item first"))?;
                    ensure!(index < array.len(), t("Select an item first"));
                    let tag = array
                        .get(index)
                        .and_then(|n| n.get("tag"))
                        .and_then(toml_edit::Item::as_str);
                    let new_tag = incoming["outbounds"]
                        .as_array_of_tables()
                        .and_then(|a| a.get(0))
                        .and_then(|n| n.get("tag"))
                        .and_then(toml_edit::Item::as_str);
                    ensure!(
                        tag == new_tag,
                        t("Keep the selected node tag when overwriting")
                    );
                    array.remove(index);
                    position = Some(index);
                }
            }
        }
        MergeTarget::Rules => {
            ensure!(
                !doc.contains_key("routing"),
                t("Routing configuration uses top-level fields without a [routing] table")
            );
            normalize_rules_in(&mut doc)?;
            let incoming_rules = incoming
                .get("routing")
                .and_then(toml_edit::Item::as_table_like)
                .unwrap_or(incoming.as_table())
                .get("rules")
                .and_then(toml_edit::Item::as_array_of_tables);
            match mode {
                MergeMode::Append => {}
                MergeMode::Replace => {
                    doc.remove("rules");
                }
                MergeMode::Overwrite(index) => {
                    ensure!(
                        incoming_rules.is_some_and(|a| a.len() == 1),
                        t("Choose exactly one imported item")
                    );
                    let array = doc
                        .get_mut("rules")
                        .and_then(toml_edit::Item::as_array_of_tables_mut)
                        .context(t("Select an item first"))?;
                    ensure!(index < array.len(), t("Select an item first"));
                    array.remove(index);
                    position = Some(index);
                }
            }
        }
    }
    let result = match target {
        MergeTarget::Outbounds => append_nodes(incoming, &doc.to_string())?,
        MergeTarget::Rules => append_rules(incoming, &doc.to_string())?,
    };
    let mut doc: toml_edit::DocumentMut = result.text.parse()?;
    if let Some(index) = position {
        let array = match target {
            MergeTarget::Outbounds => doc["outbounds"].as_array_of_tables_mut().unwrap(),
            MergeTarget::Rules => doc["rules"].as_array_of_tables_mut().unwrap(),
        };
        let mut tables: Vec<_> = array.iter().cloned().collect();
        let table = tables.pop().unwrap();
        tables.insert(index, table);
        *array = tables.into_iter().collect();
    }
    match target {
        MergeTarget::Outbounds => {
            let value: toml::Table = toml::from_str(&doc.to_string())?;
            let tags: std::collections::HashSet<String> = value
                .get("outbounds")
                .and_then(toml::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|n| n.get("tag").and_then(toml::Value::as_str))
                .map(str::to_owned)
                .collect();
            let groups: std::collections::BTreeMap<String, astra_model::groups::Group> = value
                .get("proxy_groups")
                .cloned()
                .map(toml::Value::try_into)
                .transpose()?
                .unwrap_or_default();
            astra_model::groups::validate(&groups, &tags).map_err(anyhow::Error::msg)?;
        }
        MergeTarget::Rules => {
            if let Some(rules) = doc
                .get("rules")
                .and_then(toml_edit::Item::as_array_of_tables)
            {
                for rule in rules {
                    if rule.get("kind").and_then(toml_edit::Item::as_str) == Some("rule_set") {
                        let name = rule
                            .get("value")
                            .and_then(toml_edit::Item::as_str)
                            .context(t("Missing rule set"))?;
                        ensure!(
                            doc.get("rule_sets")
                                .and_then(toml_edit::Item::as_table_like)
                                .is_some_and(|sets| sets.get(name).is_some()),
                            t("Missing rule set")
                        );
                    }
                }
            }
        }
    }
    crate::edit::position_tables(doc.as_table_mut(), &mut 0);
    finish_document(doc)
}

fn normalize_rules_in(doc: &mut toml_edit::DocumentMut) -> Result<()> {
    normalize_collection(doc, "rules")?;
    if let Some(routing) = doc
        .get_mut("routing")
        .and_then(toml_edit::Item::as_table_like_mut)
    {
        if let Some(array) = routing.get("rules").and_then(toml_edit::Item::as_array) {
            let mut tables = toml_edit::ArrayOfTables::new();
            for item in array {
                tables.push(
                    item.as_inline_table()
                        .context(t("Invalid configuration"))?
                        .clone()
                        .into_table(),
                );
            }
            routing.insert("rules", toml_edit::Item::ArrayOfTables(tables));
        }
    }
    Ok(())
}

fn normalize_collection(doc: &mut toml_edit::DocumentMut, key: &str) -> Result<()> {
    if let Some(array) = doc.get(key).and_then(toml_edit::Item::as_array) {
        let mut tables = toml_edit::ArrayOfTables::new();
        for item in array {
            tables.push(
                item.as_inline_table()
                    .context(t("Invalid configuration"))?
                    .clone()
                    .into_table(),
            );
        }
        doc[key] = toml_edit::Item::ArrayOfTables(tables);
    }
    Ok(())
}

fn read_routing_input(input: &str, directory: &Path) -> Result<(String, PathBuf, Option<bool>)> {
    let trimmed = input.trim();
    let candidate = Path::new(trimmed);
    let path = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        directory.join(candidate)
    };
    if path.is_file() {
        let yaml = path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("yaml") || s.eq_ignore_ascii_case("yml"));
        let toml = path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("toml"));
        ensure!(yaml || toml, t("Choose one TOML or YAML file"));
        let (source, base) = read_file(&path)?;
        return Ok((source, base, Some(yaml)));
    }
    Ok((input.to_owned(), directory.to_path_buf(), None))
}

fn rebase_routing_paths(doc: &mut toml_edit::DocumentMut, base: &Path) {
    for key in ["geoip_database", "geosite_database"] {
        if let Some(item) = doc.get_mut(key) {
            rebase(item, base);
        }
    }
    if let Some(sets) = doc
        .get_mut("rule_sets")
        .and_then(toml_edit::Item::as_table_like_mut)
    {
        for (_, set) in sets.iter_mut() {
            if let Some(item) = set.as_table_like_mut().and_then(|s| s.get_mut("path")) {
                rebase(item, base);
            }
        }
    }
}

fn read_input(input: &str, directory: &Path) -> Result<(String, PathBuf)> {
    let trimmed = input.trim();
    let path = Path::new(trimmed);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        directory.join(path)
    };
    if path.is_file() {
        return read_file(&path);
    }
    Ok((input.to_owned(), directory.to_path_buf()))
}

fn read_file(path: &Path) -> Result<(String, PathBuf)> {
    ensure!(path.is_file(), t("Choose one TOML or YAML file"));
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= LIMIT, t("Configuration exceeds 480 KiB"));
    let source = String::from_utf8(bytes).context(t("Configuration must be UTF-8"))?;
    Ok((
        source,
        path.parent().unwrap_or(Path::new(".")).to_path_buf(),
    ))
}
fn doc_group_names(current: &str) -> Result<Vec<String>> {
    let doc: toml::Value = toml::from_str(current)?;
    Ok(doc
        .get("proxy_groups")
        .and_then(toml::Value::as_table)
        .map(|v| v.keys().cloned().collect())
        .unwrap_or_default())
}

pub fn load(path: &Path, kind: Kind, current: &str) -> Result<Imported> {
    ensure!(path.is_file(), t("Choose one TOML or YAML file"));
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= LIMIT, t("Configuration exceeds 480 KiB"));
    let source = String::from_utf8(bytes).context(t("Configuration must be UTF-8"))?;
    let source = source.trim_start_matches('\u{feff}');
    if astra_convert::share::is_share(source) {
        return links(source, kind, current);
    }
    let base = path.parent().context("Missing import directory")?;
    let yaml = path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("yaml") || s.eq_ignore_ascii_case("yml"));
    ensure!(
        kind != Kind::Server || !yaml,
        "Server configurations require native TOML"
    );
    let (text, mut warnings) = if yaml {
        let converted = astra_convert::convert(
            source,
            &astra_convert::Options {
                base_dir: base.to_path_buf(),
                strict_rules: true,
                ..Default::default()
            },
        )?;
        (converted.core, converted.warnings)
    } else {
        ensure!(
            path.extension()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case("toml")),
            t("Choose one TOML or YAML file")
        );
        (source.to_owned(), Vec::new())
    };
    let mut doc: toml_edit::DocumentMut = text.parse().context(t("Invalid configuration"))?;
    // Reject the opposite core's or legacy unmerged rule document before replacing the draft.
    let core = [
        "standalone",
        "standalone_outbound",
        "outbounds",
        "proxy_groups",
        "subscriptions",
        "socks5_listen",
        "http_listen",
        "mixed_listen",
        "tun",
        "tproxy",
        "redirect",
        "dns",
        "process_bindings",
    ]
    .iter()
    .any(|key| doc.contains_key(key));
    let legacy_rule = [
        "socket",
        "rules",
        "default_action",
        "rule_sets",
        "geoip_database",
        "geosite_database",
    ]
    .iter()
    .any(|key| doc.contains_key(key));
    ensure!(
        match kind {
            Kind::Core => core && !legacy_rule && !doc.contains_key("listeners"),
            Kind::Server => doc.contains_key("listeners") && !core && !legacy_rule,
        },
        t("Configuration does not match this core")
    );
    if kind == Kind::Core && doc.remove("routing").is_some() {
        warnings.push(
            t("Ignored [routing]; import routing rules in the Rules page (<name>.routing.toml)")
                .into(),
        );
    }
    if kind == Kind::Server {
        normalize_collection(&mut doc, "listeners")?;
        if let Some(listeners) = doc
            .get_mut("listeners")
            .and_then(toml_edit::Item::as_array_of_tables_mut)
        {
            for listener in listeners.iter_mut() {
                if let Some(tls) = listener
                    .get_mut("tls")
                    .and_then(toml_edit::Item::as_table_like_mut)
                {
                    for key in ["certificate", "private_key"] {
                        if let Some(item) = tls.get_mut(key) {
                            rebase(item, base);
                        }
                    }
                }
            }
        }
    }
    let text = doc.to_string();
    ensure!(text.len() <= LIMIT, t("Configuration exceeds 480 KiB"));
    Ok(Imported { text, warnings })
}

fn rebase(item: &mut toml_edit::Item, base: &Path) {
    if let Some(value) = item.as_str().filter(|s| !s.is_empty()) {
        let path = Path::new(value);
        if path.is_relative() {
            *item = toml_edit::value(base.join(path).to_string_lossy().into_owned());
        }
    }
}

#[cfg(test)]
#[path = "test/import_test.rs"]
pub(crate) mod tests;
