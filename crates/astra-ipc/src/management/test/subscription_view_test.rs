use super::*;
use astra_model::config::{
    protocol::OutboundConfig,
    subscription::{SubscriptionOverlay, SubscriptionOverlayCache},
};

fn socks_node(tag: &str, password: Option<&str>) -> OutboundConfig {
    OutboundConfig::Socks5 {
        tag: tag.into(),
        dialer_proxy: None,
        server: "127.0.0.1:7890".into(),
        username: password.map(|_| "user".into()),
        password: password.map(str::to_owned),
    }
}

#[test]
fn overlay_caches_stay_valid_across_core_edits_and_reject_mismatched_urls_or_legacy_format() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory = std::env::temp_dir().join(format!(
        "astra-subscription-view-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir(&directory).unwrap();
    let path = directory.join("proxy.toml");
    let base = "[subscriptions.a]\nurl='https://example.com/a'\n[subscriptions.b]\nurl='https://example.com/b'\nmanaged_nodes=['old']\n";
    std::fs::write(&path, base).unwrap();

    let cache = SubscriptionOverlayCache::new(BTreeMap::from([
        (
            "a".into(),
            SubscriptionOverlay {
                url: "https://example.com/a".into(),
                outbounds: vec![socks_node("one", Some("credential"))],
                managed_nodes: vec!["one".into(), "missing".into(), "one".into()],
                ..Default::default()
            },
        ),
        (
            "b".into(),
            SubscriptionOverlay {
                url: "https://example.com/b".into(),
                outbounds: vec![socks_node("two", None)],
                managed_nodes: vec!["two".into()],
                ..Default::default()
            },
        ),
    ]));
    let cache_path = path.with_extension("subscription-cache.json");
    std::fs::write(&cache_path, serde_json::to_vec(&cache).unwrap()).unwrap();

    let views = read(&path).unwrap();
    assert_eq!(views["a"].tags, ["one"]);
    assert_eq!(views["b"].tags, ["two"]);
    assert!(!serde_json::to_string(&views)
        .unwrap()
        .contains("credential"));

    // Editing unrelated comments or core settings does NOT invalidate pure-overlay cache.
    std::fs::write(&path, format!("{base}\n#changed\nsocks5_listen='127.0.0.1:1080'\n")).unwrap();
    assert_eq!(read(&path).unwrap()["a"].tags, ["one"]);

    // Changing a subscription URL ignores stale overlay for that subscription only.
    std::fs::write(
        &path,
        base.replace("https://example.com/a", "https://example.com/a-v2"),
    )
    .unwrap();
    let views = read(&path).unwrap();
    assert!(views["a"].tags.is_empty());
    assert_eq!(views["b"].tags, ["two"]);

    // Invalid or legacy {base, effective} cache falls back to core.toml managed_nodes.
    std::fs::write(&path, base).unwrap();
    std::fs::write(&cache_path, "invalid").unwrap();
    assert_eq!(read(&path).unwrap()["b"].tags, ["old"]);

    let legacy_cache = serde_json::json!({
        "base": base,
        "effective": "[[outbounds]]\ntag='one'\n",
        "subscriptions": { "a": { "url": "https://example.com/a", "managed_nodes": ["one"] } }
    });
    std::fs::write(&cache_path, legacy_cache.to_string()).unwrap();
    assert!(read(&path).unwrap()["a"].tags.is_empty());

    // Legacy [subscription] in core.toml migrates to __legacy__ and reads overlay cache.
    let old_base = base.replace("[subscriptions.a]", "[subscription]");
    std::fs::write(&path, &old_base).unwrap();
    let mut legacy_overlay = cache.clone();
    let a = legacy_overlay.subscriptions.remove("a").unwrap();
    legacy_overlay.subscriptions.insert("__legacy__".into(), a);
    std::fs::write(&cache_path, serde_json::to_vec(&legacy_overlay).unwrap()).unwrap();
    let views = read(&path).unwrap();
    assert_eq!(views["__legacy__"].tags, ["one"]);
    assert_eq!(views["b"].tags, ["two"]);

    std::fs::remove_file(cache_path).unwrap();
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(directory).unwrap();
}

#[test]
fn reads_subscriptions_from_node_files_companion_and_legacy_core() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory = std::env::temp_dir().join(format!(
        "astra-subscription-view-nodes-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir(&directory).unwrap();
    let core_path = directory.join("core.toml");
    let hk_path = directory.join("core.hk.nodes.toml");
    let companion_path = directory.join("core.nodes.toml");
    let manual_path = directory.join("manual.toml");

    std::fs::write(
        &core_path,
        "\
node_files = ['core.hk.nodes.toml', 'manual.toml', 'missing.nodes.toml']
[subscriptions.legacy]
url = 'https://example.com/legacy'
managed_nodes = ['legacy-node']
",
    )
    .unwrap();
    std::fs::write(
        &hk_path,
        "\
[subscription]
url = 'https://example.com/hk'
managed_nodes = ['hk-1', 'stale-node']

[[outbounds]]
tag = 'hk-1'
kind = 'socks5'
server = '127.0.0.1:1080'
password = 'secret-hk-password'

[[outbounds]]
tag = 'manual-in-hk'
kind = 'socks5'
server = '127.0.0.1:1081'
",
    )
    .unwrap();
    std::fs::write(
        &companion_path,
        "\
[subscription]
url = 'https://example.com/comp'
managed_nodes = ['comp-1']

[[outbounds]]
tag = 'comp-1'
kind = 'socks5'
server = '127.0.0.1:1082'
",
    )
    .unwrap();
    std::fs::write(
        &manual_path,
        "[[outbounds]]\ntag = 'plain'\nkind = 'socks5'\nserver = '127.0.0.1:1083'\n",
    )
    .unwrap();

    let views = read_in(&directory, &core_path).unwrap();
    assert_eq!(views.len(), 3);
    assert_eq!(views["legacy"].url, "https://example.com/legacy");
    assert_eq!(views["legacy"].tags, ["legacy-node"]);
    assert_eq!(views["hk"].url, "https://example.com/hk");
    assert_eq!(views["hk"].tags, ["hk-1"]);
    assert_eq!(views["subscription"].url, "https://example.com/comp");
    assert_eq!(views["subscription"].tags, ["comp-1"]);
    assert!(!serde_json::to_string(&views)
        .unwrap()
        .contains("secret-hk-password"));

    std::fs::remove_file(manual_path).unwrap();
    std::fs::remove_file(companion_path).unwrap();
    std::fs::remove_file(hk_path).unwrap();
    std::fs::remove_file(core_path).unwrap();
    std::fs::remove_dir(directory).unwrap();
}

#[test]
fn node_file_subscriptions_handle_cache_fallback_and_duplicate_stems() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory = std::env::temp_dir().join(format!(
        "astra-subscription-view-fallback-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir_all(directory.join("nodes")).unwrap();
    let core_path = directory.join("core.toml");
    let sub1 = directory.join("core.hk.nodes.toml");
    let sub2 = directory.join("nodes/hk.nodes.toml");

    std::fs::write(
        &core_path,
        "node_files = ['core.hk.nodes.toml', 'nodes/hk.nodes.toml']\n",
    )
    .unwrap();
    // Unfetched node file with empty outbounds falls back to overlay cache if present.
    std::fs::write(&sub1, "[subscription]\nurl = 'https://example.com/hk1'\n").unwrap();
    std::fs::write(
        &sub2,
        "[subscription]\nurl = 'https://example.com/hk2'\nmanaged_nodes = ['hk2-a']\n[[outbounds]]\ntag = 'hk2-a'\nkind = 'socks5'\nserver = '127.0.0.1:1080'\n",
    )
    .unwrap();

    let cache = SubscriptionOverlayCache::new(BTreeMap::from([(
        "hk".into(),
        SubscriptionOverlay {
            url: "https://example.com/hk1".into(),
            outbounds: vec![socks_node("cached-hk", None)],
            managed_nodes: vec!["cached-hk".into()],
            ..Default::default()
        },
    )]));
    let cache_path = core_path.with_extension("subscription-cache.json");
    std::fs::write(&cache_path, serde_json::to_vec(&cache).unwrap()).unwrap();

    let views = read_in(&directory, &core_path).unwrap();
    assert_eq!(views["hk"].url, "https://example.com/hk1");
    assert_eq!(views["hk"].tags, ["cached-hk"]);
    assert_eq!(views["hk-2"].url, "https://example.com/hk2");
    assert_eq!(views["hk-2"].tags, ["hk2-a"]);

    std::fs::remove_file(cache_path).unwrap();
    std::fs::remove_file(sub2).unwrap();
    std::fs::remove_dir(directory.join("nodes")).unwrap();
    std::fs::remove_file(sub1).unwrap();
    std::fs::remove_file(core_path).unwrap();
    std::fs::remove_dir(directory).unwrap();
}
