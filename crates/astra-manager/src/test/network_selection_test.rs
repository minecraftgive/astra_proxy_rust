use super::*;
use astra_model::runtime::{Group, Member};

const CONFIG: &str = r#"
[[outbounds]]
kind="socks5"
tag="node-a"
server="127.0.0.1:1080"
[[outbounds]]
kind="socks5"
tag="node-b"
server="127.0.0.1:1081"
[proxy_groups.outer]
mode="select"
members=["inner"]
interface="outer0"
[proxy_groups.inner]
mode="auto"
members=["node-a","node-b"]
interface="inner0"
[egress]
interface="default0"
[tun]
"#;

fn egress(interface: Option<&str>) -> EgressStatus {
    EgressStatus {
        mode: "auto".into(),
        configured_interface: None,
        interface: interface.map(str::to_owned),
        friendly_name: None,
        gateway: None,
        gateway6: None,
    }
}

fn group(name: &str, mode: &str, selected: &str, members: &[&str]) -> Group {
    Group {
        name: name.into(),
        mode: mode.into(),
        selected: Some(selected.into()),
        testing: false,
        members: members
            .iter()
            .map(|name| Member {
                name: (*name).into(),
                delay_ms: None,
                alive: None,
            })
            .collect(),
    }
}
fn runtime() -> Snapshot {
    Snapshot {
        pid: std::process::id(),
        tun: true,
        groups: vec![
            group("outer", "select", "inner", &["inner"]),
            group("inner", "url-test", "node-a", &["node-a", "node-b"]),
        ],
        ..Default::default()
    }
}

#[test]
fn reconstructs_every_layer_and_outer_binding_wins() {
    let pinned = rebuild(CONFIG, "outer", Some(&runtime()), None).unwrap();
    assert_eq!(pinned.leaf_tag, "node-a");
    assert_eq!(pinned.effective_interface.as_deref(), Some("outer0"));
    assert_eq!(pinned.interface_source.as_deref(), Some("group:outer"));
    assert_eq!(
        pinned
            .selection_chain
            .iter()
            .map(|h| h.group.as_str())
            .collect::<Vec<_>>(),
        ["outer", "inner"]
    );
    assert_eq!(
        pinned.selection_chain[1].interface.as_deref(),
        Some("inner0")
    );
    assert_eq!(pinned.node.as_ref().unwrap().tag(), "node-a");
    let no_outer = CONFIG.replace("interface=\"outer0\"", "");
    assert_eq!(
        rebuild(&no_outer, "outer", Some(&runtime()), None)
            .unwrap()
            .effective_interface
            .as_deref(),
        Some("inner0")
    );
    let no_groups = no_outer.replace("interface=\"inner0\"", "");
    assert_eq!(
        rebuild(&no_groups, "outer", Some(&runtime()), None)
            .unwrap()
            .interface_source
            .as_deref(),
        Some("config.egress.interface")
    );
}

#[test]
fn outer_descendant_pin_keeps_skipped_group_bindings_without_using_its_selection() {
    let mut snapshot = runtime();
    snapshot.groups[0].selected = Some("node-a".into());
    snapshot.groups[1].selected = Some("node-b".into());
    let pinned = rebuild(
        &CONFIG.replace("interface=\"outer0\"", ""),
        "outer",
        Some(&snapshot),
        None,
    )
    .unwrap();
    assert_eq!(pinned.leaf_tag, "node-a");
    assert_eq!(pinned.selection_chain[0].selected, "inner");
    assert_eq!(pinned.selection_chain[1].selected, "node-a");
    assert_eq!(
        pinned.selection_chain[1].source,
        "outer_selection:outer:node-a"
    );
    assert_eq!(pinned.effective_interface.as_deref(), Some("inner0"));
}

#[test]
fn incomplete_unknown_balanced_or_changed_paths_are_never_guessed() {
    let mut bad = runtime();
    bad.truncated = true;
    assert!(rebuild(CONFIG, "outer", Some(&bad), None)
        .unwrap_err()
        .to_string()
        .contains("truncated"));
    bad = runtime();
    bad.groups.pop();
    assert!(rebuild(CONFIG, "outer", Some(&bad), None)
        .unwrap_err()
        .to_string()
        .contains("Missing runtime"));
    bad = runtime();
    bad.groups[1].selected = None;
    assert!(rebuild(CONFIG, "outer", Some(&bad), None).is_err());
    bad = runtime();
    bad.groups[1].selected = Some("subscription-not-in-source".into());
    assert!(rebuild(CONFIG, "outer", Some(&bad), None).is_err());
    bad = runtime();
    bad.groups[1].members.pop();
    assert!(rebuild(CONFIG, "outer", Some(&bad), None)
        .unwrap_err()
        .to_string()
        .contains("membership"));
    bad = runtime();
    bad.groups[1].mode = "fallback".into();
    assert!(rebuild(CONFIG, "outer", Some(&bad), None)
        .unwrap_err()
        .to_string()
        .contains("mode"));
    bad.groups[1].mode = "load-balance".into();
    assert!(rebuild(
        &CONFIG.replace("mode=\"auto\"", "mode=\"load_balance\""),
        "outer",
        Some(&bad),
        None,
    )
    .unwrap_err()
    .to_string()
    .contains("Load-balance"));
    let first = rebuild(CONFIG, "outer", Some(&runtime()), None).unwrap();
    bad = runtime();
    bad.groups[1].selected = Some("node-b".into());
    assert!(!same_path(
        &first,
        &rebuild(CONFIG, "outer", Some(&bad), None).unwrap()
    ));
}

#[test]
fn concrete_node_and_direct_need_no_group_choice_but_keep_default_binding() {
    let mut snapshot = runtime();
    snapshot.truncated = true;
    let pinned = rebuild(CONFIG, "node-a", Some(&snapshot), None).unwrap();
    assert!(pinned.selection_chain.is_empty());
    assert_eq!(pinned.effective_interface.as_deref(), Some("default0"));
    assert_eq!(
        rebuild(CONFIG, "node-a", None, None).unwrap().leaf_tag,
        "node-a"
    );
    let direct = rebuild(CONFIG, "DIRECT", None, None).unwrap();
    assert_eq!(direct.leaf_tag, "DIRECT");
    assert!(direct.node.is_none());
    assert!(rebuild(CONFIG, "outer", None, None).is_err());
    assert!(rebuild(CONFIG, "REJECT", None, None).is_err());
}

#[test]
fn runtime_tun_state_controls_fallback_and_auto_interface_is_not_invented() {
    let mut tun_off = runtime();
    tun_off.tun = false;
    // Named [egress] still applies even when TUN is off.
    assert_eq!(
        rebuild(CONFIG, "node-a", Some(&tun_off), None)
            .unwrap()
            .effective_interface
            .as_deref(),
        Some("default0")
    );
    // System [egress] uses OS routing (None) when TUN is off, and runtime egress when TUN is on.
    let system_cfg = CONFIG.replace("interface=\"default0\"", "interface=\"system\"");
    assert_eq!(
        rebuild(&system_cfg, "node-a", Some(&tun_off), None)
            .unwrap()
            .effective_interface,
        None
    );
    assert!(rebuild(&system_cfg, "node-a", Some(&runtime()), None)
        .unwrap_err()
        .to_string()
        .contains("automatic"));
    let resolved_system =
        rebuild(&system_cfg, "node-a", Some(&runtime()), Some(&egress(Some("en0")))).unwrap();
    assert_eq!(resolved_system.effective_interface.as_deref(), Some("en0"));
    assert_eq!(
        resolved_system.interface_source.as_deref(),
        Some("runtime.egress.interface")
    );

    // Auto [egress] errors when runtime or TUN is active without runtime_egress,
    // and resolves from runtime_egress when provided.
    let automatic = CONFIG.replace("interface=\"default0\"", "interface=\"auto\"");
    assert!(rebuild(&automatic, "node-a", Some(&runtime()), None)
        .unwrap_err()
        .to_string()
        .contains("automatic"));
    assert!(rebuild(&automatic, "node-a", Some(&tun_off), None)
        .unwrap_err()
        .to_string()
        .contains("automatic"));
    assert!(rebuild(&automatic, "node-a", None, None)
        .unwrap_err()
        .to_string()
        .contains("automatic"));
    let resolved_auto =
        rebuild(&automatic, "node-a", Some(&runtime()), Some(&egress(Some("en0")))).unwrap();
    assert_eq!(resolved_auto.effective_interface.as_deref(), Some("en0"));
    assert_eq!(
        resolved_auto.interface_source.as_deref(),
        Some("runtime.egress.interface")
    );
    assert_eq!(
        rebuild(&automatic, "outer", Some(&runtime()), None)
            .unwrap()
            .effective_interface
            .as_deref(),
        Some("outer0")
    );

    // Offline with TUN off falls back to OS routing when no adapter is found.
    let no_tun = CONFIG.split("[egress]").next().unwrap();
    assert!(rebuild(no_tun, "node-a", Some(&runtime()), None).is_err());
    assert_eq!(
        rebuild(no_tun, "node-a", None, None)
            .unwrap()
            .effective_interface,
        None
    );
    assert_eq!(
        rebuild(no_tun, "node-a", None, Some(&egress(Some("en0"))))
            .unwrap()
            .effective_interface
            .as_deref(),
        Some("en0")
    );

    // Group hop "auto" and "system" follow the same rules and override [egress].
    let group_auto = CONFIG.replace("interface=\"outer0\"", "interface=\"auto\"");
    assert!(rebuild(&group_auto, "outer", Some(&runtime()), None).is_err());
    let pinned_group_auto =
        rebuild(&group_auto, "outer", Some(&runtime()), Some(&egress(Some("en7")))).unwrap();
    assert_eq!(pinned_group_auto.effective_interface.as_deref(), Some("en7"));
    assert_eq!(
        pinned_group_auto.interface_source.as_deref(),
        Some("runtime.egress.interface")
    );
    let group_system = CONFIG.replace("interface=\"outer0\"", "interface=\"system\"");
    assert_eq!(
        rebuild(&group_system, "outer", Some(&tun_off), None)
            .unwrap()
            .effective_interface,
        None
    );
    assert!(rebuild(&group_system, "outer", Some(&runtime()), None).is_err());
    let pinned_group_system =
        rebuild(&group_system, "outer", Some(&runtime()), Some(&egress(Some("en7")))).unwrap();
    assert_eq!(
        pinned_group_system.effective_interface.as_deref(),
        Some("en7")
    );
}

#[test]
fn unversioned_subscription_nodes_and_parse_errors_do_not_expose_credentials() {
    let source = CONFIG.to_owned()
        + "\n[subscriptions.feed]\nurl='https://subscription.invalid/feed'\nmanaged_nodes=['node-a']\n";
    assert!(rebuild(&source, "node-a", Some(&runtime()), None)
        .unwrap_err()
        .to_string()
        .contains("effective configuration version"));
    let error = rebuild(
        "[[outbounds]]\npassword=\"NEVER_REPORT_THIS_SECRET",
        "node",
        None,
        None,
    )
    .unwrap_err();
    assert!(!format!("{error:#}").contains("NEVER_REPORT_THIS_SECRET"));
    assert!(!format!("{error:?}").contains("NEVER_REPORT_THIS_SECRET"));
}

#[test]
fn rebuild_with_nodes_merges_external_and_companion_sources_and_resolves_ca_file() {
    let root = tempfile::tempdir().unwrap();
    let dir = std::fs::canonicalize(root.path()).unwrap();
    let core_path = dir.join("core.toml");
    let sub_dir = dir.join("nodes");
    std::fs::create_dir_all(&sub_dir).unwrap();
    let ext_path = sub_dir.join("shared.toml");
    let comp_path = astra_model::config::nodes::nodes_path_for(&core_path);

    let core_text = "\
socks5_listen = '127.0.0.1:1080'
node_files = ['nodes/shared.toml']
[proxy_groups.PROXY]
mode = 'select'
members = ['ext-tls', 'comp-node']
";
    let ext_text = "\
[[outbounds]]
tag = 'ext-tls'
kind = 'native'
[outbounds.config]
protocol = 'trojan'
server = 'example.com'
port = 443
password = 'secret'
[outbounds.config.tls]
server_name = 'example.com'
ca_file = 'ca.pem'
";
    let comp_text = "\
[[outbounds]]
tag = 'comp-node'
kind = 'socks5'
server = '127.0.0.1:1081'
";
    std::fs::write(&core_path, core_text).unwrap();
    std::fs::write(&ext_path, ext_text).unwrap();
    std::fs::write(&comp_path, comp_text).unwrap();

    let snap = Snapshot {
        pid: std::process::id(),
        tun: false,
        groups: vec![group(
            "PROXY",
            "select",
            "ext-tls",
            &["ext-tls", "comp-node"],
        )],
        ..Default::default()
    };

    let pinned = rebuild_with_nodes(
        Some(&core_path),
        core_text,
        None,
        "PROXY",
        Some(&snap),
        Some(&egress(Some("en0"))),
    )
    .unwrap();
    assert_eq!(pinned.leaf_tag, "ext-tls");
    let expected_ca = sub_dir.join("ca.pem").to_string_lossy().into_owned();
    let node_json = serde_json::to_value(pinned.node.unwrap()).unwrap();
    assert_eq!(node_json["config"]["tls"]["ca_file"], expected_ca);
}

#[test]
fn rebuild_with_nodes_merges_node_file_proxy_groups() {
    let root = tempfile::tempdir().unwrap();
    let dir = std::fs::canonicalize(root.path()).unwrap();
    let core_path = dir.join("core.toml");
    let ext_path = dir.join("nodes/group.nodes.toml");
    std::fs::create_dir_all(ext_path.parent().unwrap()).unwrap();

    let core_text = "\
socks5_listen = '127.0.0.1:1080'
node_files = ['nodes/group.nodes.toml']
[proxy_groups.PROXY]
mode = 'select'
members = ['NODE-GROUP']
";
    let ext_text = "\
[proxy_groups.NODE-GROUP]
mode = 'select'
members = ['ext-node']

[[outbounds]]
tag = 'ext-node'
kind = 'socks5'
server = '127.0.0.1:1081'
";
    std::fs::write(&core_path, core_text).unwrap();
    std::fs::write(&ext_path, ext_text).unwrap();

    let snap = Snapshot {
        pid: std::process::id(),
        tun: false,
        groups: vec![
            group("PROXY", "select", "NODE-GROUP", &["NODE-GROUP"]),
            group("NODE-GROUP", "select", "ext-node", &["ext-node"]),
        ],
        ..Default::default()
    };

    let pinned = rebuild_with_nodes(
        Some(&core_path),
        core_text,
        None,
        "PROXY",
        Some(&snap),
        Some(&egress(Some("en0"))),
    )
    .unwrap();
    assert_eq!(pinned.leaf_tag, "ext-node");
    assert_eq!(pinned.selection_chain.len(), 2);
}
