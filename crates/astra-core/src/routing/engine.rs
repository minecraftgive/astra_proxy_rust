use anyhow::{bail, Context, Result};
use astra_model::Network;
use astra_model::RouteAction;
use astra_model::RouteRequest;
use ipnet::IpNet;
use std::{
    borrow::Cow,
    cmp::Reverse,
    collections::{BinaryHeap, HashMap},
    net::IpAddr,
    path::Path,
};

use crate::routing::data::RuleSetExt;
pub use astra_model::config::routing::{RoutingConfig, RuleSpec};
#[derive(Debug, Clone, Copy)]
struct Entry {
    index: u32,
    action: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    RuleSet,
    Geosite,
    Geoip,
    DomainKeyword,
    DomainRegex,
    DomainSubdomain,
    DomainPattern,
    ProcessName,
    ProcessPath,
    DomainExact,
    DomainSuffix,
    IpCidr,
    Port,
    Network,
}
impl Kind {
    fn parse(value: &str) -> Result<Self> {
        Ok(match value {
            "rule_set" => Self::RuleSet,
            "geosite" => Self::Geosite,
            "geoip" => Self::Geoip,
            "domain_keyword" => Self::DomainKeyword,
            "domain_regex" => Self::DomainRegex,
            "domain_subdomain" => Self::DomainSubdomain,
            "domain_pattern" => Self::DomainPattern,
            "process_name" => Self::ProcessName,
            "process_path" => Self::ProcessPath,
            "domain_exact" => Self::DomainExact,
            "domain_suffix" => Self::DomainSuffix,
            "ip_cidr" => Self::IpCidr,
            "port" => Self::Port,
            "network" => Self::Network,
            other => bail!("unsupported rule kind: {other}"),
        })
    }
}

struct ExpandedRule {
    kind: Kind,
    value: String,
    action: u32,
}

#[derive(Debug)]
pub struct RuleSource {
    index: usize,
    end: usize,
    kind: String,
    value: String,
}
pub enum DecisionPath<'a> {
    Rule {
        source: &'a RuleSource,
        expanded_index: usize,
    },
    Local,
    Default,
}
impl DecisionPath<'_> {
    pub fn rule_number(&self) -> Option<usize> {
        match self {
            Self::Rule { source, .. } => Some(source.index),
            Self::Local | Self::Default => None,
        }
    }

    pub fn rule_summary(&self) -> Option<String> {
        match self {
            Self::Rule { source, .. } => Some(format!("{}({})", source.kind, source.value)),
            Self::Local => Some("direct_local".into()),
            Self::Default => Some("MATCH".into()),
        }
    }

    pub fn expanded_index(&self) -> Option<usize> {
        match self {
            Self::Rule { expanded_index, .. } => Some(*expanded_index),
            Self::Local | Self::Default => None,
        }
    }

    pub fn source_condition(&self) -> Option<(String, String)> {
        match self {
            Self::Rule { source, .. } => Some((source.kind.clone(), source.value.clone())),
            Self::Local | Self::Default => None,
        }
    }
}
impl std::fmt::Display for DecisionPath<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rule {
                source,
                expanded_index,
            } => write!(
                f,
                "rules[{}] -> {}({:?}) -> compiled[{}]",
                source.index, source.kind, source.value, expanded_index
            ),
            Self::Local => f.write_str("direct_local -> DIRECT"),
            Self::Default => f.write_str("default_action"),
        }
    }
}
pub struct Decision<'a> {
    pub action: RouteAction,
    pub path: DecisionPath<'a>,
}

const MMDB_METADATA_MARKER: &[u8] = b"\xab\xcd\xefMaxMind.com";
const MMDB_METADATA_MAX_SIZE: usize = 128 * 1024;

fn looks_like_mmdb(bytes: &[u8]) -> bool {
    let start = bytes.len().saturating_sub(MMDB_METADATA_MAX_SIZE);
    bytes[start..]
        .windows(MMDB_METADATA_MARKER.len())
        .rev()
        .any(|window| window == MMDB_METADATA_MARKER)
}

#[derive(Debug)]
enum GeoDatabase {
    Mmdb(maxminddb::Reader<Vec<u8>>),
    Dat(crate::routing::data::geoip::Database),
}
impl GeoDatabase {
    fn decode(bytes: &[u8], categories: &[String], validate_unselected: bool) -> Result<Self> {
        if looks_like_mmdb(bytes) {
            if let Ok(reader) = maxminddb::Reader::from_source(bytes.to_vec()) {
                return Ok(Self::Mmdb(reader));
            }
        }
        let dat = if validate_unselected {
            crate::routing::data::geoip::Database::decode_selected(bytes, categories)
        } else {
            crate::routing::data::geoip::Database::decode_selected_fast(bytes, categories)
        };
        Ok(Self::Dat(
            dat.context("expected a valid MMDB or geoip.dat database")?,
        ))
    }
}

type CompiledPattern = (Box<[Box<str>]>, Entry);

#[derive(Debug)]
pub struct RuleEngine {
    sources: Vec<RuleSource>,
    actions: Vec<RouteAction>,
    default: RouteAction,
    direct_local: bool,
    geoip: Option<GeoDatabase>,
    countries: HashMap<Box<str>, Entry>,
    /// Non-LAN `GeoDatabase::Dat` countries sorted by `entry.index` ascending for early exit.
    countries_dat: Vec<(Box<str>, Entry)>,
    keywords: Vec<(Box<str>, Entry)>,
    keyword_matcher: Option<aho_corasick::AhoCorasick>,
    regexes: Vec<(Box<str>, Entry)>,
    regex_fallback: Vec<regex::Regex>,
    /// All `regexes` in one automaton: a lookup scans the domain once instead
    /// of once per pattern. `None` only if the combined set exceeds its limits.
    regex_set: Option<regex::RegexSet>,
    patterns: HashMap<usize, Vec<CompiledPattern>>,
    subdomains: HashMap<Box<str>, Entry>,
    process_name: HashMap<Box<str>, Entry>,
    process_path: HashMap<Box<str>, Entry>,
    exact: HashMap<Box<str>, Entry>,
    suffix: HashMap<Box<str>, Entry>,
    port: HashMap<u16, Entry>,
    network: HashMap<u8, Entry>,
    /// Flat sorted non-overlapping IPv4 CIDR intervals resolved by earliest `entry.index`.
    v4: Vec<(u32, u32, Entry)>,
    /// Flat sorted non-overlapping IPv6 CIDR intervals resolved by earliest `entry.index`.
    v6: Vec<(u128, u128, Entry)>,
    /// Original CIDR specs `(network, prefix_len, entry_index)` retained for `condition_at`.
    v4_cidrs: Vec<(u32, u8, u32)>,
    v6_cidrs: Vec<(u128, u8, u32)>,
    min_geoip_idx: u32,
    min_v4_idx: u32,
    min_v6_idx: u32,
    min_exact_idx: u32,
    min_suffix_idx: u32,
    min_regex_idx: u32,
    min_keyword_idx: u32,
    min_pattern_idx: u32,
}

fn compile_regex(pattern: &str) -> Result<regex::Regex> {
    crate::routing::data::compile_domain_regex(pattern)
}

/// Compile all domain regexes into a single `RegexSet` in one pass.
/// Only falls back to compiling individual `Regex` entries if `RegexSetBuilder::build`
/// fails (either to report the exact invalid pattern error or when the combined
/// automaton exceeds `size_limit`).
fn compile_regex_set<S: AsRef<str>>(
    patterns: &[S],
) -> Result<(Option<regex::RegexSet>, Vec<regex::Regex>)> {
    if patterns.is_empty() {
        return Ok((None, Vec::new()));
    }
    for pattern in patterns {
        anyhow::ensure!(
            pattern.as_ref().len() <= 4096,
            "domain regex exceeds 4096 bytes"
        );
    }
    match regex::RegexSetBuilder::new(patterns.iter().map(AsRef::as_ref))
        .case_insensitive(true)
        .size_limit((2 * 1024 * 1024 * patterns.len()).min(256 * 1024 * 1024))
        .build()
    {
        Ok(set) => Ok((Some(set), Vec::new())),
        Err(error) => {
            let fallback = patterns
                .iter()
                .map(|pattern| compile_regex(pattern.as_ref()))
                .collect::<Result<Vec<_>>>()?;
            tracing::warn!(%error, "domain regexes are matched one by one");
            Ok((None, fallback))
        }
    }
}

fn compile_regex_set_entries(
    regexes: &[(Box<str>, Entry)],
) -> Result<(Option<regex::RegexSet>, Vec<regex::Regex>)> {
    if regexes.is_empty() {
        return Ok((None, Vec::new()));
    }
    for (pattern, _) in regexes {
        anyhow::ensure!(pattern.len() <= 4096, "domain regex exceeds 4096 bytes");
    }
    match regex::RegexSetBuilder::new(regexes.iter().map(|(regex, _)| regex.as_ref()))
        .case_insensitive(true)
        .size_limit((2 * 1024 * 1024 * regexes.len()).min(256 * 1024 * 1024))
        .build()
    {
        Ok(set) => Ok((Some(set), Vec::new())),
        Err(error) => {
            let fallback = regexes
                .iter()
                .map(|(pattern, _)| compile_regex(pattern))
                .collect::<Result<Vec<_>>>()?;
            tracing::warn!(%error, "domain regexes are matched one by one");
            Ok((None, fallback))
        }
    }
}

fn lowercase(value: &str) -> Cow<'_, str> {
    if value.is_ascii() && !value.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Borrowed(value)
    } else {
        Cow::Owned(value.to_lowercase())
    }
}
fn ascii_lowercase(value: &str) -> Cow<'_, str> {
    if !value.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Borrowed(value)
    } else {
        Cow::Owned(value.to_ascii_lowercase())
    }
}
fn ascii_uppercase(value: &str) -> Cow<'_, str> {
    if !value.bytes().any(|b| b.is_ascii_lowercase()) {
        Cow::Borrowed(value)
    } else {
        Cow::Owned(value.to_ascii_uppercase())
    }
}
fn process_path(value: &str) -> Cow<'_, str> {
    if value.contains('\\') {
        Cow::Owned(value.replace('\\', "/").to_lowercase())
    } else if value.as_bytes().get(1) == Some(&b':') {
        lowercase(value)
    } else {
        Cow::Borrowed(value)
    }
}

fn local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.to_ipv4_mapped().map_or_else(
            || ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
            |ip| local_ip(IpAddr::V4(ip)),
        ),
    }
}

fn resource_unavailable(error: &anyhow::Error) -> bool {
    if error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<std::io::Error>())
        .any(|cause| {
            matches!(
                cause.kind(),
                std::io::ErrorKind::NotFound
                    | std::io::ErrorKind::TimedOut
                    | std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::NotConnected
            )
        })
    {
        return true;
    }

    let text = format!("{error:#}").to_ascii_lowercase();
    (text.contains("resource download failed")
        || text.contains("no such file")
        || text.contains("not found")
        || text.contains("timed out")
        || text.contains("connection refused")
        || text.contains("network is unreachable"))
        && !text.contains("invalid")
        && !text.contains("unsupported")
        && !text.contains("corrupt")
        && !text.contains("category not found")
}

fn skip_unavailable_rules(
    rules: &mut Vec<ExpandedRule>,
    sources: &mut [RuleSource],
    skip: impl Fn(&ExpandedRule) -> bool,
) {
    let original = std::mem::take(rules);
    let mut retained = Vec::with_capacity(original.len());
    let mut input = original.into_iter();
    let mut previous_end = 0;
    for source in sources {
        let count = source.end - previous_end;
        previous_end = source.end;
        retained.extend(input.by_ref().take(count).filter(|rule| !skip(rule)));
        source.end = retained.len();
    }
    retained.extend(input.filter(|rule| !skip(rule)));
    *rules = retained;
}

use astra_model::config::routing::parse_action;

fn consider<'a>(best: &mut Option<&'a Entry>, candidate: Option<&'a Entry>) {
    if let Some(entry) = candidate {
        if best.is_none_or(|current| entry.index < current.index) {
            *best = Some(entry);
        }
    }
}

#[inline]
fn can_beat(best: Option<&Entry>, min_idx: u32) -> bool {
    min_idx != u32::MAX && best.is_none_or(|current| min_idx < current.index)
}

/// Zero-allocation equivalent of `normalize_domain(s).map(|_| ())`.
fn validate_domain(s: &str) -> Result<()> {
    let d = s.trim_end_matches('.');
    if d.is_empty()
        || d.len() > 253
        || d.chars().any(char::is_whitespace)
        || d.contains([',', '/', '\\', '+', '\0'])
        || d.split('.').any(str::is_empty)
    {
        bail!("invalid domain rule: {s}");
    }
    Ok(())
}

/// Insert a validated domain into `map`, avoiding intermediate `String` allocation
/// when `raw` is already lowercase without a trailing dot (the common GeoSite case).
fn insert_domain_entry(
    map: &mut HashMap<Box<str>, Entry>,
    raw: &str,
    entry: Entry,
) -> Result<()> {
    anyhow::ensure!(!raw.contains('*'), "use domain_pattern for wildcards");
    if !raw.ends_with('.') && !raw.bytes().any(|b| b.is_ascii_uppercase()) {
        validate_domain(raw)?;
        if !map.contains_key(raw) {
            map.insert(Box::from(raw), entry);
        }
        return Ok(());
    }
    let key = normalize_domain(raw)?;
    map.entry(key.into_boxed_str()).or_insert(entry);
    Ok(())
}

trait CidrAddr: Copy + Ord {
    fn checked_add_one(self) -> Option<Self>;
    fn sub_one(self) -> Self;
}

impl CidrAddr for u32 {
    #[inline]
    fn checked_add_one(self) -> Option<Self> {
        self.checked_add(1)
    }
    #[inline]
    fn sub_one(self) -> Self {
        self - 1
    }
}

impl CidrAddr for u128 {
    #[inline]
    fn checked_add_one(self) -> Option<Self> {
        self.checked_add(1)
    }
    #[inline]
    fn sub_one(self) -> Self {
        self - 1
    }
}

/// Flatten potentially overlapping inclusive CIDR intervals into a sorted,
/// non-overlapping table where each address maps to the lowest-`index` matching rule.
fn build_cidr_table<T: CidrAddr>(mut raw: Vec<(T, T, Entry)>) -> Vec<(T, T, Entry)> {
    if raw.is_empty() {
        return Vec::new();
    }
    raw.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.index.cmp(&b.2.index)));
    let mut active: BinaryHeap<Reverse<(u32, T, u32)>> = BinaryHeap::new();
    let mut out: Vec<(T, T, Entry)> = Vec::with_capacity(raw.len());
    let mut i = 0usize;
    let mut cur = raw[0].0;

    while i < raw.len() || !active.is_empty() {
        if active.is_empty() {
            cur = raw[i].0;
        }
        while i < raw.len() && raw[i].0 <= cur {
            let (_, end, entry) = raw[i];
            active.push(Reverse((entry.index, end, entry.action)));
            i += 1;
        }
        while let Some(&Reverse((_, end, _))) = active.peek() {
            if end < cur {
                active.pop();
            } else {
                break;
            }
        }
        let Some(&Reverse((best_idx, best_end, best_action))) = active.peek() else {
            continue;
        };
        let seg_end = if i < raw.len() && raw[i].0 <= best_end {
            raw[i].0.sub_one()
        } else {
            best_end
        };
        let entry = Entry {
            index: best_idx,
            action: best_action,
        };
        if let Some(last) = out.last_mut() {
            if last.2.index == entry.index && last.1.checked_add_one() == Some(cur) {
                last.1 = seg_end;
            } else {
                out.push((cur, seg_end, entry));
            }
        } else {
            out.push((cur, seg_end, entry));
        }
        match seg_end.checked_add_one() {
            Some(next) => cur = next,
            None => break,
        }
    }
    out.shrink_to_fit();
    out
}

#[inline]
fn lookup_cidr<T: Copy + Ord>(table: &[(T, T, Entry)], ip: T) -> Option<&Entry> {
    let first = table.first()?;
    if ip < first.0 || ip > table.last()?.1 {
        return None;
    }
    let idx = table.partition_point(|&(start, _, _)| start <= ip);
    let (_, end, entry) = &table[idx - 1];
    (ip <= *end).then_some(entry)
}

#[derive(Default)]
struct GeositeCounts {
    suffix: usize,
    exact: usize,
    keyword: usize,
    regex: usize,
}

impl RuleEngine {
    #[cfg(test)]
    pub fn compile(config: &RoutingConfig) -> Result<Self> {
        Self::compile_at(config, Path::new("."))
    }
    pub fn compile_at(config: &RoutingConfig, base: &Path) -> Result<Self> {
        Self::compile_with_loader(
            config,
            base,
            &crate::routing::resource::ResourceLoader::default(),
        )
    }
    pub fn compile_with_loader(
        config: &RoutingConfig,
        base: &Path,
        loader: &crate::routing::resource::ResourceLoader,
    ) -> Result<Self> {
        config.validate_structure()?;
        fn expand(
            spec: ExpandedRule,
            config: &RoutingConfig,
            base: &Path,
            loader: &crate::routing::resource::ResourceLoader,
            active: &mut Vec<String>,
            cache: &mut HashMap<String, Vec<(Kind, String)>>,
            output: &mut Vec<ExpandedRule>,
        ) -> Result<()> {
            anyhow::ensure!(
                output.len() < 1_000_000,
                "expanded rules exceed 1000000 entries"
            );
            if spec.kind != Kind::RuleSet {
                output.push(spec);
                return Ok(());
            }
            anyhow::ensure!(
                active.len() < 32 && !active.contains(&spec.value),
                "rule-set cycle or excessive nesting: {}",
                spec.value
            );
            if !cache.contains_key(&spec.value) {
                let source = config
                    .rule_sets
                    .get(&spec.value)
                    .with_context(|| format!("unknown rule-set: {}", spec.value))?;
                if !source.enabled {
                    return Ok(());
                }
                let loaded = source
                    .load_with(base, loader)
                    .with_context(|| format!("load rule-set {}", spec.value));
                let loaded = match loaded {
                    Ok(value) => value,
                    Err(error) if resource_unavailable(&error) => {
                        tracing::warn!(rule_set=%spec.value, error=%error, "rule-set unavailable; skipping dependent rules");
                        cache.insert(spec.value.clone(), Vec::new());
                        return Ok(());
                    }
                    Err(error) => return Err(error),
                };
                let loaded = loaded
                    .into_iter()
                    .map(|matcher| Ok((Kind::parse(&matcher.kind)?, matcher.value)))
                    .collect::<Result<_>>()?;
                cache.insert(spec.value.clone(), loaded);
            }
            active.push(spec.value.clone());
            for index in 0..cache[&spec.value].len() {
                let (kind, value) = &cache[&spec.value][index];
                let nested = ExpandedRule {
                    kind: *kind,
                    value: value.clone(),
                    action: spec.action,
                };
                expand(nested, config, base, loader, active, cache, output)?;
            }
            active.pop();
            Ok(())
        }
        let mut rules = Vec::new();
        let mut sources = Vec::new();
        let mut cache = HashMap::new();
        let mut actions = Vec::new();
        let mut action_ids = HashMap::new();
        for (index, spec) in config.rules.iter().enumerate() {
            let action = match action_ids.get(spec.action.as_str()) {
                Some(&id) => id,
                None => {
                    let action = parse_action(&spec.action)
                        .with_context(|| format!("rules[{}] action", index + 1))?;
                    let id = u32::try_from(actions.len()).context("too many rule actions")?;
                    actions.push(action);
                    action_ids.insert(spec.action.as_str(), id);
                    id
                }
            };
            expand(
                ExpandedRule {
                    kind: Kind::parse(&spec.kind)?,
                    value: spec.value.clone(),
                    action,
                },
                config,
                base,
                loader,
                &mut Vec::new(),
                &mut cache,
                &mut rules,
            )
            .with_context(|| format!("rules[{}]", index + 1))?;
            sources.push(RuleSource {
                index: index + 1,
                end: rules.len(),
                kind: spec.kind.clone(),
                value: spec.value.clone(),
            });
        }
        drop(cache);
        drop(action_ids);
        let mut geosite_path = None;
        if rules.iter().any(|rule| rule.kind == Kind::Geosite) {
            match config.geosite_database.as_deref() {
                Some(path) if !path.is_empty() => {
                    geosite_path = Some(path);
                }
                _ => {
                    tracing::warn!("GEOSITE database unavailable; skipping dependent rules");
                    skip_unavailable_rules(&mut rules, &mut sources, |rule| {
                        rule.kind == Kind::Geosite
                    });
                }
            }
        }
        let geosite_selectors: Vec<String> = if geosite_path.is_some() {
            rules
                .iter()
                .filter(|r| r.kind == Kind::Geosite)
                .map(|r| r.value.clone())
                .collect()
        } else {
            Vec::new()
        };
        let non_geosite_count = rules.iter().filter(|rule| rule.kind != Kind::Geosite).count();
        let has_non_geosite_regex = rules.iter().any(|rule| rule.kind == Kind::DomainRegex);

        let geoip_categories = rules
            .iter()
            .filter(|r| r.kind == Kind::Geoip && !r.value.eq_ignore_ascii_case("LAN"))
            .map(|r| crate::routing::data::geoip::category(&r.value))
            .collect::<Result<Vec<_>>>()?;
        let mut geoip_path = None;
        if !geoip_categories.is_empty() {
            if let Some(path) = config.geoip_database.as_deref() {
                geoip_path = Some(path);
            } else {
                tracing::warn!("GEOIP database unavailable; skipping dependent rules");
                skip_unavailable_rules(&mut rules, &mut sources, |rule| {
                    rule.kind == Kind::Geoip && !rule.value.eq_ignore_ascii_case("LAN")
                });
            }
        }

        let validate_geosite_unselected = config.geosite_url.is_some()
            && loader.policy() == crate::routing::resource::LoadPolicy::Refresh;
        let validate_geoip_unselected = config.geoip_url.is_some()
            && loader.policy() == crate::routing::resource::LoadPolicy::Refresh;

        let load_geosite = |path: &str| {
            loader.load_decoded(
                base,
                path,
                config.geosite_url.as_deref(),
                config.geosite_interval,
                128 * 1024 * 1024,
                |bytes| {
                    let db = if validate_geosite_unselected {
                        crate::routing::data::geosite::Database::decode_selected(
                            bytes,
                            &geosite_selectors,
                        )?
                    } else {
                        crate::routing::data::geosite::Database::decode_selected_fast(
                            bytes,
                            &geosite_selectors,
                        )?
                    };
                    let mut count = non_geosite_count;
                    let mut counts = GeositeCounts::default();
                    let mut geosite_regexes = Vec::new();
                    for selector in &geosite_selectors {
                        if let Err(err) = db.expand_with(selector, |kind, value| {
                            count += 1;
                            anyhow::ensure!(
                                count <= 1_000_000,
                                "expanded rules exceed 1000000 entries"
                            );
                            match kind {
                                "domain_regex" => {
                                    anyhow::ensure!(
                                        value.len() <= 4096,
                                        "domain regex exceeds 4096 bytes"
                                    );
                                    geosite_regexes.push(value.to_owned());
                                    counts.regex += 1;
                                }
                                "domain_keyword" => {
                                    anyhow::ensure!(
                                        !value.chars().any(char::is_whitespace),
                                        "invalid GEOSITE keyword"
                                    );
                                    counts.keyword += 1;
                                }
                                "domain_suffix" => {
                                    validate_domain(value)?;
                                    counts.suffix += 1;
                                }
                                "domain_exact" => {
                                    validate_domain(value)?;
                                    counts.exact += 1;
                                }
                                _ => {
                                    validate_domain(value)?;
                                }
                            }
                            Ok(())
                        }) {
                            // Preserve selector validation order: an earlier malformed
                            // regex must fail before a later missing group is treated as
                            // unavailable.
                            compile_regex_set(&geosite_regexes)?;
                            return Err(err);
                        }
                    }
                    let compiled = compile_regex_set(&geosite_regexes)?;
                    let reusable = (!has_non_geosite_regex).then_some(compiled);
                    Ok((db, reusable, counts))
                },
            )
        };
        let load_geoip = |path: &str| {
            loader.load_decoded(
                base,
                path,
                config.geoip_url.as_deref(),
                config.geoip_interval,
                128 * 1024 * 1024,
                |bytes| GeoDatabase::decode(bytes, &geoip_categories, validate_geoip_unselected),
            )
        };

        let (geosite_result, geoip_result) = match (geosite_path, geoip_path) {
            (Some(gs_path), Some(gi_path)) => std::thread::scope(|scope| {
                let geoip_handle = scope.spawn(|| load_geoip(gi_path));
                let gs = load_geosite(gs_path);
                let gi = geoip_handle.join().expect("geoip decode thread panicked");
                (Some(gs), Some(gi))
            }),
            (Some(gs_path), None) => (Some(load_geosite(gs_path)), None),
            (None, Some(gi_path)) => (None, Some(load_geoip(gi_path))),
            (None, None) => (None, None),
        };

        let mut reusable_regexes = None;
        let mut gs_counts = GeositeCounts::default();
        let geosite_db = match geosite_result {
            Some(Ok((database, compiled, counts))) => {
                reusable_regexes = compiled;
                gs_counts = counts;
                Some(database)
            }
            Some(Err(error)) if resource_unavailable(&error) => {
                tracing::warn!(error=%error, "GEOSITE database unavailable; skipping dependent rules");
                skip_unavailable_rules(&mut rules, &mut sources, |rule| {
                    rule.kind == Kind::Geosite
                });
                None
            }
            Some(Err(error)) => return Err(error),
            None => None,
        };

        let geoip = match geoip_result {
            Some(Ok(database)) => Some(database),
            Some(Err(error)) if resource_unavailable(&error) => {
                tracing::warn!(error=%error, "GEOIP database unavailable; skipping dependent rules");
                skip_unavailable_rules(&mut rules, &mut sources, |rule| {
                    rule.kind == Kind::Geoip && !rule.value.eq_ignore_ascii_case("LAN")
                });
                None
            }
            Some(Err(error)) => return Err(error),
            None => None,
        };

        let mut non_gs_suffix = 0usize;
        let mut non_gs_exact = 0usize;
        let mut non_gs_subdomain = 0usize;
        let mut non_gs_keyword = 0usize;
        let mut non_gs_regex = 0usize;
        let mut non_gs_cidr = 0usize;
        for r in &rules {
            match r.kind {
                Kind::DomainSuffix => non_gs_suffix += 1,
                Kind::DomainExact => non_gs_exact += 1,
                Kind::DomainSubdomain => non_gs_subdomain += 1,
                Kind::DomainKeyword => non_gs_keyword += 1,
                Kind::DomainRegex => non_gs_regex += 1,
                Kind::IpCidr => non_gs_cidr += 1,
                _ => {}
            }
        }

        let mut out = Self {
            sources,
            actions,
            default: parse_action(&config.default_action)?,
            direct_local: config.direct_local,
            geoip,
            countries: HashMap::new(),
            countries_dat: Vec::new(),
            keywords: Vec::with_capacity(non_gs_keyword + gs_counts.keyword),
            keyword_matcher: None,
            regexes: Vec::with_capacity(non_gs_regex + gs_counts.regex),
            regex_fallback: Vec::new(),
            regex_set: None,
            patterns: HashMap::new(),
            subdomains: HashMap::with_capacity(non_gs_subdomain),
            process_name: HashMap::new(),
            process_path: HashMap::new(),
            exact: HashMap::with_capacity(non_gs_exact + gs_counts.exact),
            suffix: HashMap::with_capacity(non_gs_suffix + gs_counts.suffix),
            port: HashMap::new(),
            network: HashMap::new(),
            v4: Vec::new(),
            v6: Vec::new(),
            v4_cidrs: Vec::with_capacity(non_gs_cidr),
            v6_cidrs: Vec::new(),
            min_geoip_idx: u32::MAX,
            min_v4_idx: u32::MAX,
            min_v6_idx: u32::MAX,
            min_exact_idx: u32::MAX,
            min_suffix_idx: u32::MAX,
            min_regex_idx: u32::MAX,
            min_keyword_idx: u32::MAX,
            min_pattern_idx: u32::MAX,
        };
        let mut v4_raw: Vec<(u32, u32, Entry)> = Vec::with_capacity(non_gs_cidr);
        let mut v6_raw: Vec<(u128, u128, Entry)> = Vec::new();
        let mut input = rules.into_iter();
        let mut previous_end = 0usize;
        let mut expanded_count = 0usize;

        for source in &mut out.sources {
            let count = source.end - previous_end;
            previous_end = source.end;
            for r in input.by_ref().take(count) {
                if r.kind == Kind::Geosite {
                    let db = geosite_db.as_ref().expect("geosite database loaded");
                    let action = r.action;
                    db.expand_with(&r.value, |kind, value| {
                        anyhow::ensure!(
                            expanded_count < 1_000_000,
                            "expanded rules exceed 1000000 entries"
                        );
                        let entry = Entry {
                            index: u32::try_from(expanded_count)
                                .context("too many expanded rules")?,
                            action,
                        };
                        expanded_count += 1;
                        match kind {
                            "domain_suffix" => {
                                anyhow::ensure!(
                                    !value.contains('*'),
                                    "use domain_pattern for wildcards"
                                );
                                if !value.ends_with('.')
                                    && !value.bytes().any(|b| b.is_ascii_uppercase())
                                {
                                    if !out.suffix.contains_key(value) {
                                        out.suffix.insert(Box::from(value), entry);
                                    }
                                } else {
                                    let key = normalize_domain(value)?;
                                    out.suffix.entry(key.into_boxed_str()).or_insert(entry);
                                }
                            }
                            "domain_exact" => {
                                anyhow::ensure!(
                                    !value.contains('*'),
                                    "use domain_pattern for wildcards"
                                );
                                if !value.ends_with('.')
                                    && !value.bytes().any(|b| b.is_ascii_uppercase())
                                {
                                    if !out.exact.contains_key(value) {
                                        out.exact.insert(Box::from(value), entry);
                                    }
                                } else {
                                    let key = normalize_domain(value)?;
                                    out.exact.entry(key.into_boxed_str()).or_insert(entry);
                                }
                            }
                            "domain_keyword" => {
                                anyhow::ensure!(
                                    !value.is_empty()
                                        && value.len() <= 253
                                        && !value.chars().any(char::is_whitespace),
                                    "invalid domain keyword"
                                );
                                out.keywords.push((
                                    ascii_lowercase(value).into_owned().into_boxed_str(),
                                    entry,
                                ));
                            }
                            "domain_regex" => {
                                out.regexes.push((Box::from(value), entry));
                            }
                            other => bail!("unsupported rule kind: {other}"),
                        }
                        Ok(())
                    })?;
                    continue;
                }
                anyhow::ensure!(
                    expanded_count < 1_000_000,
                    "expanded rules exceed 1000000 entries"
                );
                let entry = Entry {
                    index: u32::try_from(expanded_count).context("too many expanded rules")?,
                    action: r.action,
                };
                expanded_count += 1;
                match r.kind {
                    Kind::Geoip => {
                        let code = crate::routing::data::geoip::category(&r.value)?;
                        out.countries.entry(code.into_boxed_str()).or_insert(entry);
                    }
                    Kind::DomainKeyword => {
                        anyhow::ensure!(
                            !r.value.is_empty()
                                && r.value.len() <= 253
                                && !r.value.chars().any(char::is_whitespace),
                            "invalid domain keyword"
                        );
                        out.keywords
                            .push((r.value.to_ascii_lowercase().into_boxed_str(), entry));
                    }
                    Kind::DomainRegex => {
                        out.regexes.push((r.value.into_boxed_str(), entry));
                    }
                    Kind::DomainSubdomain => {
                        insert_domain_entry(&mut out.subdomains, &r.value, entry)?;
                    }
                    Kind::DomainPattern => {
                        let key = normalize_domain(&r.value)?;
                        anyhow::ensure!(
                            key.split('.').all(|part| !part.is_empty()
                                && (!part.contains('*') || part == "*")),
                            "invalid domain pattern"
                        );
                        let labels: Box<[Box<str>]> = key.split('.').map(Box::from).collect();
                        out.patterns
                            .entry(labels.len())
                            .or_default()
                            .push((labels, entry));
                    }
                    Kind::ProcessName | Kind::ProcessPath => {
                        if r.value.trim().is_empty()
                            || r.value.len() > 4096
                            || r.value.contains('\0')
                        {
                            bail!("invalid process rule: {}", r.value);
                        }
                        if r.kind == Kind::ProcessName {
                            if r.value.contains(['/', '\\']) {
                                bail!("process_name expects a file name");
                            }
                            out.process_name
                                .entry(r.value.to_lowercase().into_boxed_str())
                                .or_insert(entry);
                        } else {
                            if !r.value.starts_with('/')
                                && !r.value.starts_with("\\\\")
                                && !(r.value.as_bytes().get(1) == Some(&b':')
                                    && matches!(r.value.as_bytes().get(2), Some(b'/' | b'\\')))
                            {
                                bail!("process_path expects an absolute executable path");
                            }
                            out.process_path
                                .entry(process_path(&r.value).into_owned().into_boxed_str())
                                .or_insert(entry);
                        }
                    }
                    Kind::DomainExact => {
                        insert_domain_entry(&mut out.exact, &r.value, entry)?;
                    }
                    Kind::DomainSuffix => {
                        insert_domain_entry(&mut out.suffix, &r.value, entry)?;
                    }
                    Kind::IpCidr => {
                        let net: IpNet = r
                            .value
                            .parse()
                            .with_context(|| format!("invalid cidr {}", r.value))?;
                        match net {
                            IpNet::V4(n) => {
                                let bits = n.prefix_len();
                                let start = u32::from(n.network());
                                let end = u32::from(n.broadcast());
                                v4_raw.push((start, end, entry));
                                out.v4_cidrs.push((start, bits, entry.index));
                            }
                            IpNet::V6(n) => {
                                let bits = n.prefix_len();
                                let start = u128::from(n.network());
                                let end = u128::from(n.broadcast());
                                v6_raw.push((start, end, entry));
                                out.v6_cidrs.push((start, bits, entry.index));
                            }
                        }
                    }
                    Kind::Port => {
                        let port: u16 = r
                            .value
                            .parse()
                            .with_context(|| format!("invalid port {}", r.value))?;
                        if port == 0 {
                            bail!("port 0 is not a valid destination");
                        }
                        out.port.entry(port).or_insert(entry);
                    }
                    Kind::Network => {
                        let proto = match r.value.as_str() {
                            "tcp" => 1,
                            "udp" => 2,
                            _ => bail!("invalid network: {}", r.value),
                        };
                        out.network.entry(proto).or_insert(entry);
                    }
                    Kind::RuleSet | Kind::Geosite => unreachable!("rules were expanded"),
                }
            }
            source.end = expanded_count;
        }
        drop(geosite_db);
        out.v4 = build_cidr_table(v4_raw);
        out.v6 = build_cidr_table(v6_raw);
        if matches!(out.geoip, Some(GeoDatabase::Dat(_))) {
            let mut dat_countries: Vec<(Box<str>, Entry)> = out
                .countries
                .iter()
                .filter(|(name, _)| name.as_ref() != "LAN")
                .map(|(name, &entry)| (name.clone(), entry))
                .collect();
            dat_countries.sort_unstable_by_key(|(_, entry)| entry.index);
            out.countries_dat = dat_countries;
        }
        if let Some((set, fallback)) = reusable_regexes {
            debug_assert!(set.is_some() || fallback.len() == out.regexes.len());
            out.regex_set = set;
            out.regex_fallback = fallback;
        } else {
            let (set, fallback) = compile_regex_set_entries(&out.regexes)?;
            out.regex_set = set;
            out.regex_fallback = fallback;
        }
        if !out.keywords.is_empty() {
            out.keyword_matcher = Some(
                aho_corasick::AhoCorasick::new(
                    out.keywords.iter().map(|(keyword, _)| keyword.as_ref()),
                )
                .context("compile domain keyword matcher")?,
            );
        }
        out.min_geoip_idx = out
            .countries
            .values()
            .map(|e| e.index)
            .min()
            .unwrap_or(u32::MAX);
        out.min_v4_idx = out
            .v4
            .iter()
            .map(|(_, _, e)| e.index)
            .min()
            .unwrap_or(u32::MAX);
        out.min_v6_idx = out
            .v6
            .iter()
            .map(|(_, _, e)| e.index)
            .min()
            .unwrap_or(u32::MAX);
        out.min_exact_idx = out
            .exact
            .values()
            .map(|e| e.index)
            .min()
            .unwrap_or(u32::MAX);
        out.min_suffix_idx = out
            .suffix
            .values()
            .chain(out.subdomains.values())
            .map(|e| e.index)
            .min()
            .unwrap_or(u32::MAX);
        out.min_regex_idx = out
            .regexes
            .first()
            .map(|(_, e)| e.index)
            .unwrap_or(u32::MAX);
        out.min_keyword_idx = out
            .keywords
            .first()
            .map(|(_, e)| e.index)
            .unwrap_or(u32::MAX);
        out.min_pattern_idx = out
            .patterns
            .values()
            .filter_map(|v| v.first().map(|(_, e)| e.index))
            .min()
            .unwrap_or(u32::MAX);
        out.sources.shrink_to_fit();
        out.actions.shrink_to_fit();
        out.countries.shrink_to_fit();
        out.countries_dat.shrink_to_fit();
        out.keywords.shrink_to_fit();
        out.regexes.shrink_to_fit();
        for patterns in out.patterns.values_mut() {
            patterns.shrink_to_fit();
        }
        out.patterns.shrink_to_fit();
        out.subdomains.shrink_to_fit();
        out.process_name.shrink_to_fit();
        out.process_path.shrink_to_fit();
        out.exact.shrink_to_fit();
        out.suffix.shrink_to_fit();
        out.port.shrink_to_fit();
        out.network.shrink_to_fit();
        out.v4_cidrs.shrink_to_fit();
        out.v6_cidrs.shrink_to_fit();
        #[cfg(not(any(windows, target_os = "linux")))]
        for (kind, index) in [
            ("process_name", &out.process_name),
            ("process_path", &out.process_path),
        ] {
            if !index.is_empty() {
                eprintln!("WARN Live traffic skips {kind} rules on {} because local process attribution is unavailable", std::env::consts::OS);
            }
        }
        Ok(out)
    }

    #[cfg(test)]
    pub fn decide(&self, req: &RouteRequest) -> RouteAction {
        self.decision(req).action
    }
    pub fn decision(&self, req: &RouteRequest) -> Decision<'_> {
        self.decision_query(
            req.destination_ip,
            &req.target,
            req.network,
            req.process.as_ref(),
        )
    }
    pub(crate) fn decision_query(
        &self,
        destination_ip: Option<IpAddr>,
        target: &astra_model::Target,
        network: Network,
        process: Option<&astra_model::ProcessInfo>,
    ) -> Decision<'_> {
        let mut best: Option<&Entry> = None;

        if let Some(process) = process {
            if !self.process_name.is_empty() {
                consider(
                    &mut best,
                    self.process_name.get(lowercase(&process.name).as_ref()),
                );
            }
            if !self.process_path.is_empty() {
                consider(
                    &mut best,
                    self.process_path.get(process_path(&process.path).as_ref()),
                );
            }
        }

        if !self.port.is_empty() {
            consider(&mut best, self.port.get(&target.port));
        }
        if !self.network.is_empty() {
            let netkey = match network {
                Network::Tcp => 1,
                Network::Udp => 2,
            };
            consider(&mut best, self.network.get(&netkey));
        }

        let host_ip = target.host.parse::<IpAddr>().ok();
        let destination_ip = destination_ip.or(host_ip);
        if let Some(ip) = destination_ip {
            if can_beat(best, self.min_geoip_idx) {
                if local_ip(ip) {
                    consider(&mut best, self.countries.get("LAN"));
                }
                if let Some(GeoDatabase::Dat(db)) = &self.geoip {
                    for (name, entry) in &self.countries_dat {
                        if !can_beat(best, entry.index) {
                            break;
                        }
                        if db.matches(name, ip) {
                            best = Some(entry);
                            break;
                        }
                    }
                }
                if can_beat(best, self.min_geoip_idx) {
                    if let Some(GeoDatabase::Mmdb(reader)) = &self.geoip {
                        if let Ok(result) = reader.lookup(ip.to_canonical()) {
                            if let Ok(Some(country)) = result.decode::<maxminddb::geoip2::Country>()
                            {
                                if let Some(code) = country
                                    .country
                                    .iso_code
                                    .or(country.registered_country.iso_code)
                                {
                                    consider(
                                        &mut best,
                                        self.countries.get(ascii_uppercase(code).as_ref()),
                                    );
                                }
                            } else if let Ok(Some(code)) = result.decode::<String>() {
                                consider(
                                    &mut best,
                                    self.countries.get(ascii_uppercase(&code).as_ref()),
                                );
                            } else if let Ok(Some(codes)) = result.decode::<Vec<String>>() {
                                for code in codes {
                                    consider(
                                        &mut best,
                                        self.countries.get(ascii_uppercase(&code).as_ref()),
                                    );
                                }
                            }
                        }
                    }
                }
            }
            match ip {
                IpAddr::V4(addr) => {
                    if can_beat(best, self.min_v4_idx) {
                        consider(&mut best, lookup_cidr(&self.v4, u32::from(addr)));
                    }
                }
                IpAddr::V6(addr) => {
                    if can_beat(best, self.min_v6_idx) {
                        consider(&mut best, lookup_cidr(&self.v6, u128::from(addr)));
                    }
                }
            }
        }
        let min_domain_idx = self
            .min_exact_idx
            .min(self.min_suffix_idx)
            .min(self.min_regex_idx)
            .min(self.min_keyword_idx)
            .min(self.min_pattern_idx);
        if host_ip.is_none() && can_beat(best, min_domain_idx) {
            let domain = ascii_lowercase(target.host.trim_end_matches('.'));
            if can_beat(best, self.min_exact_idx) {
                consider(&mut best, self.exact.get(domain.as_ref()));
            }
            if can_beat(best, self.min_suffix_idx) {
                let mut segment = domain.as_ref();
                loop {
                    consider(&mut best, self.suffix.get(segment));
                    if let Some((_, rest)) = segment.split_once('.') {
                        segment = rest;
                        consider(&mut best, self.subdomains.get(segment));
                    } else {
                        break;
                    }
                }
            }
            if can_beat(best, self.min_regex_idx) {
                match &self.regex_set {
                    Some(set) => {
                        for index in set.matches(domain.as_ref()).iter() {
                            consider(&mut best, Some(&self.regexes[index].1));
                        }
                    }
                    None => {
                        for (pattern, (_, entry)) in self.regex_fallback.iter().zip(&self.regexes) {
                            if !can_beat(best, entry.index) {
                                break;
                            }
                            if pattern.is_match(domain.as_ref()) {
                                best = Some(entry);
                                break;
                            }
                        }
                    }
                }
            }
            if can_beat(best, self.min_keyword_idx) {
                if let Some(matcher) = &self.keyword_matcher {
                    // Overlapping matches preserve earliest-rule precedence even
                    // when an earlier keyword is contained in a later one.
                    for matched in matcher.find_overlapping_iter(domain.as_bytes()) {
                        consider(
                            &mut best,
                            Some(&self.keywords[matched.pattern().as_usize()].1),
                        );
                    }
                }
            }
            if can_beat(best, self.min_pattern_idx) {
                let mut stack_labels = [""; 128];
                let mut count = 0usize;
                let mut overflow: Option<Vec<&str>> = None;
                for label in domain.split('.') {
                    if let Some(vec) = &mut overflow {
                        vec.push(label);
                    } else if count < stack_labels.len() {
                        stack_labels[count] = label;
                        count += 1;
                    } else {
                        let mut vec = Vec::with_capacity(160);
                        vec.extend_from_slice(&stack_labels);
                        vec.push(label);
                        overflow = Some(vec);
                    }
                }
                let labels: &[&str] = match &overflow {
                    Some(vec) => vec.as_slice(),
                    None => &stack_labels[..count],
                };
                if let Some(patterns) = self.patterns.get(&labels.len()) {
                    for (expected, entry) in patterns {
                        if !can_beat(best, entry.index) {
                            break;
                        }
                        if labels.iter().zip(expected.iter()).all(|(label, expected)| {
                            expected.as_ref() == "*" || *label == expected.as_ref()
                        }) {
                            best = Some(entry);
                            break;
                        }
                    }
                }
            }
        }
        if let Some(entry) = best {
            // Each source occupies a contiguous range, including after GEOSITE expansion.
            // Keep one provenance record per configured rule, not per expanded domain.
            let source = &self.sources[self
                .sources
                .partition_point(|s| s.end <= entry.index as usize)];
            Decision {
                action: self.actions[entry.action as usize].clone(),
                path: DecisionPath::Rule {
                    source,
                    expanded_index: entry.index as usize + 1,
                },
            }
        } else if self.direct_local && destination_ip.is_some_and(local_ip) {
            Decision {
                action: RouteAction::Direct,
                path: DecisionPath::Local,
            }
        } else {
            Decision {
                action: self.default.clone(),
                path: DecisionPath::Default,
            }
        }
    }

    /// Reverse lookup is only used by an explicit explanation query, avoiding
    /// a second copy of every expanded provider/GeoSite entry in memory.
    pub fn matched_condition(&self, path: &DecisionPath<'_>) -> Option<(String, String)> {
        let DecisionPath::Rule { expanded_index, .. } = path else {
            return None;
        };
        self.condition_at(*expanded_index)
    }

    pub fn condition_at(&self, expanded_index: usize) -> Option<(String, String)> {
        let index = expanded_index.checked_sub(1)?;
        for (kind, entries) in [
            ("domain_exact", &self.exact),
            ("domain_suffix", &self.suffix),
            ("domain_subdomain", &self.subdomains),
            ("process_name", &self.process_name),
            ("process_path", &self.process_path),
            ("geoip", &self.countries),
        ] {
            if let Some((value, _)) = entries
                .iter()
                .find(|(_, entry)| entry.index as usize == index)
            {
                return Some((kind.into(), value.to_string()));
            }
        }
        if let Some((value, _)) = self
            .keywords
            .iter()
            .find(|(_, entry)| entry.index as usize == index)
        {
            return Some(("domain_keyword".into(), value.to_string()));
        }
        for patterns in self.patterns.values() {
            if let Some((labels, _)) = patterns
                .iter()
                .find(|(_, entry)| entry.index as usize == index)
            {
                return Some(("domain_pattern".into(), labels.join(".")));
            }
        }
        if let Some((regex, _)) = self
            .regexes
            .iter()
            .find(|(_, entry)| entry.index as usize == index)
        {
            return Some(("domain_regex".into(), regex.to_string()));
        }
        if let Some((value, _)) = self
            .port
            .iter()
            .find(|(_, entry)| entry.index as usize == index)
        {
            return Some(("port".into(), value.to_string()));
        }
        if let Some((value, _)) = self
            .network
            .iter()
            .find(|(_, entry)| entry.index as usize == index)
        {
            return Some((
                "network".into(),
                if *value == 1 { "tcp" } else { "udp" }.into(),
            ));
        }
        if let Some(&(value, bits, _)) = self
            .v4_cidrs
            .iter()
            .find(|(_, _, entry_index)| *entry_index as usize == index)
        {
            return Some((
                "ip_cidr".into(),
                format!("{}/{bits}", std::net::Ipv4Addr::from(value)),
            ));
        }
        if let Some(&(value, bits, _)) = self
            .v6_cidrs
            .iter()
            .find(|(_, _, entry_index)| *entry_index as usize == index)
        {
            return Some((
                "ip_cidr".into(),
                format!("{}/{bits}", std::net::Ipv6Addr::from(value)),
            ));
        }
        None
    }
}

use astra_model::config::routing::normalize_domain;

#[cfg(test)]
#[path = "../test/routing_engine_test.rs"]
mod tests;
