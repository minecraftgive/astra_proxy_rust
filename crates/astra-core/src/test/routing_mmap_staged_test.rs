use super::*;
use crate::routing::data::{geoip, geosite};
use crate::routing::engine::{RoutingConfig, RuleEngine, RuleSpec};
use crate::routing::mmap_cache;
use crate::routing::resource::{LoadPolicy, ResourceLoader};
use astra_model::{Inbound, Network, ProcessInfo, RouteAction, RouteRequest, Target};
use prost::Message;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;

fn make_request(
    host: &str,
    port: u16,
    destination_ip: Option<IpAddr>,
    network: Network,
    process: Option<(&str, &str)>,
) -> RouteRequest {
    RouteRequest {
        target: Target {
            host: host.to_owned(),
            port,
        },
        destination_ip,
        network,
        inbound: Inbound::Socks5,
        process: process.map(|(name, path)| ProcessInfo {
            pid: 42,
            name: name.to_owned(),
            path: path.to_owned(),
        }),
    }
}

const GEOSITE_PLAIN: i32 = 0;
const GEOSITE_REGEX: i32 = 1;
const GEOSITE_DOMAIN: i32 = 2;
const GEOSITE_FULL: i32 = 3;

fn write_sample_geosite(path: &Path, domains: &[(&str, i32, &str)]) {
    let mut grouped: std::collections::BTreeMap<&str, Vec<geosite::Domain>> =
        std::collections::BTreeMap::new();
    for &(code, kind, value) in domains {
        grouped.entry(code).or_default().push(geosite::Domain {
            kind,
            value: value.to_owned(),
            attribute: Vec::new(),
        });
    }
    let list = geosite::GeoSiteList {
        entry: grouped
            .into_iter()
            .map(|(code, domain)| geosite::GeoSite {
                country_code: code.to_owned(),
                domain,
            })
            .collect(),
    };
    std::fs::write(path, list.encode_to_vec()).unwrap();
}

type GeoipTestGroup<'a> = (&'a str, bool, &'a [(&'a [u8], u32)]);

fn write_sample_geoip(path: &Path, groups: &[GeoipTestGroup<'_>]) {
    let list = geoip::GeoIpList {
        entry: groups
            .iter()
            .map(|&(code, inverse, cidrs)| geoip::GeoIp {
                country_code: code.to_owned(),
                inverse_match: inverse,
                cidr: cidrs
                    .iter()
                    .map(|&(ip, prefix)| geoip::Cidr {
                        ip: ip.to_vec(),
                        prefix,
                    })
                    .collect(),
            })
            .collect(),
    };
    std::fs::write(path, list.encode_to_vec()).unwrap();
}

fn assert_engine_parity(owned: &RuleEngine, mapped: &RuleEngine, requests: &[RouteRequest]) {
    assert!(!owned.is_mapped(), "reference engine must be Owned");
    assert!(mapped.is_mapped(), "cached engine must be Mapped");
    for req in requests {
        let d_owned = owned.decision(req);
        let d_mapped = mapped.decision(req);
        assert_eq!(
            d_owned.action, d_mapped.action,
            "action mismatch for {req:?}"
        );
        assert_eq!(
            d_owned.path.rule_number(),
            d_mapped.path.rule_number(),
            "rule_number mismatch for {req:?}"
        );
        assert_eq!(
            d_owned.path.rule_summary(),
            d_mapped.path.rule_summary(),
            "rule_summary mismatch for {req:?}"
        );
        assert_eq!(
            d_owned.path.expanded_index(),
            d_mapped.path.expanded_index(),
            "expanded_index mismatch for {req:?}"
        );
        assert_eq!(
            d_owned.path.source_condition(),
            d_mapped.path.source_condition(),
            "source_condition mismatch for {req:?}"
        );
        assert_eq!(
            owned.matched_condition(&d_owned.path),
            mapped.matched_condition(&d_mapped.path),
            "matched_condition mismatch for {req:?}"
        );
    }
}

#[test]
fn owned_and_mapped_engines_have_100_percent_decision_and_explanation_parity() {
    let dir = tempfile::tempdir().unwrap();
    let geosite_path = dir.path().join("geosite.dat");
    let geoip_path = dir.path().join("geoip.dat");

    write_sample_geosite(
        &geosite_path,
        &[
            ("CN", GEOSITE_DOMAIN, "cn-site.example"),
            ("CN", GEOSITE_FULL, "exact-cn.example"),
            ("CN", GEOSITE_PLAIN, "cn-kw"),
            ("CN", GEOSITE_REGEX, r"^cn-re-[0-9]+\.test$"),
            ("ADS", GEOSITE_DOMAIN, "ads.example"),
        ],
    );
    write_sample_geoip(
        &geoip_path,
        &[
            (
                "CN",
                false,
                &[
                    (&[1, 2, 0, 0], 16),
                    (&[0x24, 0x0e, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], 32),
                ],
            ),
            (
                "NOTUS",
                true,
                &[(&[8, 8, 8, 0], 24)],
            ),
        ],
    );

    let config = RoutingConfig {
        default_action: "proxy:PROXY".into(),
        direct_local: true,
        geoip_database: Some("geoip.dat".into()),
        geoip_url: None,
        geoip_interval: 86400,
        geosite_database: Some("geosite.dat".into()),
        geosite_url: None,
        geosite_interval: 86400,
        rule_sets: Default::default(),
        rules: vec![
            RuleSpec {
                kind: "domain_exact".into(),
                value: "exact.example".into(),
                action: "block".into(),
            },
            RuleSpec {
                kind: "domain_subdomain".into(),
                value: "sub.example".into(),
                action: "direct".into(),
            },
            RuleSpec {
                kind: "domain_suffix".into(),
                value: "suffix.example".into(),
                action: "proxy:EDGE".into(),
            },
            RuleSpec {
                kind: "domain_pattern".into(),
                value: "api.*.pattern.test".into(),
                action: "block".into(),
            },
            RuleSpec {
                kind: "domain_keyword".into(),
                value: "tracker".into(),
                action: "block".into(),
            },
            RuleSpec {
                kind: "domain_regex".into(),
                value: r"^rx-[a-z]+\.demo$".into(),
                action: "direct".into(),
            },
            RuleSpec {
                kind: "geosite".into(),
                value: "ADS".into(),
                action: "block".into(),
            },
            RuleSpec {
                kind: "geosite".into(),
                value: "CN".into(),
                action: "direct".into(),
            },
            RuleSpec {
                kind: "ip_cidr".into(),
                value: "198.51.100.128/25".into(),
                action: "block".into(),
            },
            RuleSpec {
                kind: "ip_cidr".into(),
                value: "198.51.100.0/24".into(),
                action: "direct".into(),
            },
            RuleSpec {
                kind: "ip_cidr".into(),
                value: "2001:db8:1::/48".into(),
                action: "block".into(),
            },
            RuleSpec {
                kind: "ip_cidr".into(),
                value: "2001:db8::/32".into(),
                action: "direct".into(),
            },
            RuleSpec {
                kind: "geoip".into(),
                value: "LAN".into(),
                action: "direct".into(),
            },
            RuleSpec {
                kind: "geoip".into(),
                value: "CN".into(),
                action: "direct".into(),
            },
            RuleSpec {
                kind: "process_name".into(),
                value: "curl".into(),
                action: "direct".into(),
            },
            RuleSpec {
                kind: "process_path".into(),
                value: "/usr/bin/special".into(),
                action: "block".into(),
            },
            RuleSpec {
                kind: "port".into(),
                value: "8443".into(),
                action: "block".into(),
            },
            RuleSpec {
                kind: "network".into(),
                value: "udp".into(),
                action: "direct".into(),
            },
        ],
    };

    let loader = ResourceLoader::new(LoadPolicy::PreferCache);
    let owned = RuleEngine::compile_with_loader(&config, dir.path(), &loader).unwrap();
    let (mapped_cold_saved, _) = RuleEngine::compile_with_cache(&config, dir.path(), &loader).unwrap();
    let (mapped_warm, _) = RuleEngine::try_load_cached(&config, dir.path(), LoadPolicy::PreferCache)
        .unwrap()
        .expect("warm mmap cache must hit");

    let requests = vec![
        make_request("exact.example", 443, None, Network::Tcp, None),
        make_request("a.exact.example", 443, None, Network::Tcp, None),
        make_request("sub.example", 443, None, Network::Tcp, None),
        make_request("deep.sub.example", 443, None, Network::Tcp, None),
        make_request("suffix.example", 443, None, Network::Tcp, None),
        make_request("a.b.suffix.example", 443, None, Network::Tcp, None),
        make_request("api.v2.pattern.test", 443, None, Network::Tcp, None),
        make_request("my-tracker-host.net", 443, None, Network::Tcp, None),
        make_request("rx-alpha.demo", 443, None, Network::Tcp, None),
        make_request("sub.ads.example", 443, None, Network::Tcp, None),
        make_request("www.cn-site.example", 443, None, Network::Tcp, None),
        make_request("exact-cn.example", 443, None, Network::Tcp, None),
        make_request("has-cn-kw-inside.org", 443, None, Network::Tcp, None),
        make_request("cn-re-42.test", 443, None, Network::Tcp, None),
        make_request("198.51.100.200", 443, None, Network::Tcp, None),
        make_request("198.51.100.10", 443, None, Network::Tcp, None),
        make_request("2001:db8:1::1", 443, None, Network::Tcp, None),
        make_request("2001:db8:2::1", 443, None, Network::Tcp, None),
        make_request("192.168.1.10", 443, None, Network::Tcp, None),
        make_request("1.2.3.4", 443, None, Network::Tcp, None),
        make_request("240e::1", 443, None, Network::Tcp, None),
        make_request(
            "unmatched.example",
            443,
            Some(IpAddr::V6(Ipv4Addr::new(1, 2, 3, 4).to_ipv6_mapped())),
            Network::Tcp,
            None,
        ),
        make_request(
            "unmatched.example",
            443,
            None,
            Network::Tcp,
            Some(("curl", "/usr/bin/curl")),
        ),
        make_request(
            "unmatched.example",
            443,
            None,
            Network::Tcp,
            Some(("special", "/usr/bin/special")),
        ),
        make_request("unmatched.example", 8443, None, Network::Tcp, None),
        make_request("unmatched.example", 443, None, Network::Udp, None),
        make_request("completely-unmatched.example", 443, None, Network::Tcp, None),
    ];

    assert_engine_parity(&owned, &mapped_cold_saved, &requests);
    assert_engine_parity(&owned, &mapped_warm, &requests);
}

#[test]
fn mmdb_geoip_uses_zero_copy_mmap_and_matches_owned() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src/test/data/country.mmdb");
    let mmdb_copy = dir.path().join("country.mmdb");
    std::fs::copy(&fixture, &mmdb_copy).unwrap();

    let config = RoutingConfig {
        default_action: "proxy:PROXY".into(),
        direct_local: false,
        geoip_database: Some("country.mmdb".into()),
        geoip_url: None,
        geoip_interval: 86400,
        geosite_database: None,
        geosite_url: None,
        geosite_interval: 86400,
        rule_sets: Default::default(),
        rules: vec![RuleSpec {
            kind: "geoip".into(),
            value: "CN".into(),
            action: "direct".into(),
        }],
    };
    let loader = ResourceLoader::new(LoadPolicy::PreferCache);
    let owned = RuleEngine::compile_with_loader(&config, dir.path(), &loader).unwrap();
    let (mapped, _) = RuleEngine::compile_with_cache(&config, dir.path(), &loader).unwrap();
    let (warm, _) = RuleEngine::try_load_cached(&config, dir.path(), LoadPolicy::PreferCache)
        .unwrap()
        .expect("warm mmdb cache hit");

    let requests = vec![
        make_request("1.1.1.1", 443, None, Network::Tcp, None),
        make_request("223.5.5.5", 443, None, Network::Tcp, None),
        make_request("8.8.8.8", 443, None, Network::Tcp, None),
    ];
    assert_engine_parity(&owned, &mapped, &requests);
    assert_engine_parity(&owned, &warm, &requests);
}

#[test]
fn cache_invalidates_on_dat_modification_and_recovers_from_corrupt_mmap() {
    let dir = tempfile::tempdir().unwrap();
    let geosite_path = dir.path().join("geosite.dat");
    write_sample_geosite(
        &geosite_path,
        &[("TEST", GEOSITE_FULL, "first.example")],
    );

    let config = RoutingConfig {
        default_action: "direct".into(),
        direct_local: false,
        geoip_database: None,
        geoip_url: None,
        geoip_interval: 86400,
        geosite_database: Some("geosite.dat".into()),
        geosite_url: None,
        geosite_interval: 86400,
        rule_sets: Default::default(),
        rules: vec![RuleSpec {
            kind: "geosite".into(),
            value: "TEST".into(),
            action: "block".into(),
        }],
    };
    let loader = ResourceLoader::new(LoadPolicy::PreferCache);
    let (engine1, _) = RuleEngine::compile_with_cache(&config, dir.path(), &loader).unwrap();
    assert!(engine1.is_mapped());
    assert_eq!(
        engine1.decide(&make_request("first.example", 443, None, Network::Tcp, None)),
        RouteAction::Block
    );
    assert_eq!(
        engine1.decide(&make_request("second.example", 443, None, Network::Tcp, None)),
        RouteAction::Direct
    );

    // Corrupt the .mmap file on disk and verify graceful recovery + recompile.
    let probe1 = mmap_cache::probe_cache(dir.path(), &config, LoadPolicy::PreferCache).unwrap();
    let cache_file =
        mmap_cache::find_existing_cache_file(dir.path(), &probe1.key_hex24).expect("cache file");
    let mut corrupted = std::fs::read(&cache_file).unwrap();
    let mid = corrupted.len() / 2;
    corrupted[mid] ^= 0xff;
    std::fs::write(&cache_file, &corrupted).unwrap();

    assert!(
        RuleEngine::try_load_cached(&config, dir.path(), LoadPolicy::PreferCache)
            .unwrap()
            .is_none(),
        "corrupt mmap cache must be rejected"
    );
    assert!(!cache_file.exists(), "corrupt mmap cache should be removed");

    let (recovered, _) = RuleEngine::compile_with_cache(&config, dir.path(), &loader).unwrap();
    assert!(recovered.is_mapped());
    assert_eq!(
        recovered.decide(&make_request("first.example", 443, None, Network::Tcp, None)),
        RouteAction::Block
    );

    // Modify geosite.dat (different length & content) -> cache key changes, new domain takes effect.
    write_sample_geosite(
        &geosite_path,
        &[
            ("TEST", GEOSITE_FULL, "second.example"),
            ("TEST", GEOSITE_FULL, "third.example"),
        ],
    );
    let probe2 = mmap_cache::probe_cache(dir.path(), &config, LoadPolicy::PreferCache).unwrap();
    assert_ne!(probe1.key_hex24, probe2.key_hex24);
    assert!(
        RuleEngine::try_load_cached(&config, dir.path(), LoadPolicy::PreferCache)
            .unwrap()
            .is_none(),
        "stale cache key must not hit after geosite.dat modification"
    );
    let (engine2, _) = RuleEngine::compile_with_cache(&config, dir.path(), &loader).unwrap();
    assert!(engine2.is_mapped());
    assert_eq!(
        engine2.decide(&make_request("first.example", 443, None, Network::Tcp, None)),
        RouteAction::Direct
    );
    assert_eq!(
        engine2.decide(&make_request("second.example", 443, None, Network::Tcp, None)),
        RouteAction::Block
    );

    // Verify cache pruning keeps at most 4 rules-*.mmap files.
    let cache_dir = mmap_cache::primary_cache_dir(dir.path());
    for i in 0..6 {
        let mut cfg = config.clone();
        cfg.rules.push(RuleSpec {
            kind: "domain_exact".into(),
            value: format!("prune-{i}.example"),
            action: "direct".into(),
        });
        let _ = RuleEngine::compile_with_cache(&cfg, dir.path(), &loader).unwrap();
    }
    let mmap_count = std::fs::read_dir(&cache_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with("rules-") && n.ends_with(".mmap"))
        })
        .count();
    assert!(
        mmap_count <= 4,
        "expected at most 4 pruned mmap cache files, got {mmap_count}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn staged_boot_cold_miss_waits_without_misrouting_and_warm_boot_is_immediate() {
    let dir = tempfile::tempdir().unwrap();
    let geosite_path = dir.path().join("geosite.dat");
    write_sample_geosite(
        &geosite_path,
        &[("BLOCKED", GEOSITE_DOMAIN, "blocked.example")],
    );

    let core_path = dir.path().join("core.toml");
    let routing_path = astra_model::config::routing::routing_path_for(&core_path);
    std::fs::write(
        &core_path,
        "socks5_listen = '127.0.0.1:1080'\n[[outbounds]]\nkind = 'socks5'\ntag = 'edge'\nserver = '127.0.0.1:1081'\n[proxy_groups.PROXY]\nmembers = ['edge']\n",
    )
    .unwrap();
    std::fs::write(
        &routing_path,
        "default_action = 'proxy:PROXY'\ndirect_local = false\ngeosite_database = 'geosite.dat'\n[[rules]]\nkind = 'geosite'\nvalue = 'BLOCKED'\naction = 'block'\n",
    )
    .unwrap();

    // Cold staged boot: returns immediately, background compiles + persists .mmap.
    let cold_app = App::load_staged(&core_path).unwrap();
    // Routing via route_network awaits readiness so zero packets are misrouted.
    let action = cold_app
        .route_network(
            &Target {
                host: "sub.blocked.example".into(),
                port: 443,
            },
            Inbound::Socks5,
            Network::Tcp,
        )
        .await
        .unwrap();
    assert_eq!(action, RouteAction::Block);
    assert!(cold_app.rules.is_ready());
    assert_eq!(cold_app.rules.readiness(), RulesReadiness::Ready);

    // Warm staged boot: hits B2 .mmap cache synchronously, immediately ready!
    let warm_app = App::load_staged(&core_path).unwrap();
    assert!(
        warm_app.rules.is_ready(),
        "warm staged boot should hit B2 mmap cache synchronously"
    );
    assert_eq!(warm_app.rules.readiness(), RulesReadiness::Ready);
    let warm_action = warm_app
        .route_network(
            &Target {
                host: "sub.blocked.example".into(),
                port: 443,
            },
            Inbound::Socks5,
            Network::Tcp,
        )
        .await
        .unwrap();
    assert_eq!(warm_action, RouteAction::Block);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn staged_boot_falls_back_to_inline_rules_on_async_compile_failure() {
    let dir = tempfile::tempdir().unwrap();
    let corrupt_geosite = dir.path().join("corrupt.dat");
    // Write invalid protobuf bytes so async geosite decode fails with a non-unavailable error.
    std::fs::write(&corrupt_geosite, b"\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff").unwrap();

    let core_path = dir.path().join("core.toml");
    let routing_path = astra_model::config::routing::routing_path_for(&core_path);
    std::fs::write(
        &core_path,
        "socks5_listen = '127.0.0.1:1080'\n[[outbounds]]\nkind = 'socks5'\ntag = 'edge'\nserver = '127.0.0.1:1081'\n[proxy_groups.PROXY]\nmembers = ['edge']\n",
    )
    .unwrap();
    std::fs::write(
        &routing_path,
        "default_action = 'proxy:PROXY'\ndirect_local = false\ngeosite_database = 'corrupt.dat'\n[[rules]]\nkind = 'domain_exact'\nvalue = 'inline-block.example'\naction = 'block'\n[[rules]]\nkind = 'geosite'\nvalue = 'CN'\naction = 'direct'\n",
    )
    .unwrap();

    let app = App::load_staged(&core_path).unwrap();
    app.rules.wait_ready().await;
    assert_eq!(app.rules.readiness(), RulesReadiness::Degraded);

    // Inline non-geo rule still works cleanly!
    let blocked = app
        .route_network(
            &Target {
                host: "inline-block.example".into(),
                port: 443,
            },
            Inbound::Socks5,
            Network::Tcp,
        )
        .await
        .unwrap();
    assert_eq!(blocked, RouteAction::Block);

    // Default action still works cleanly!
    let other = app
        .route_network(
            &Target {
                host: "other.example".into(),
                port: 443,
            },
            Inbound::Socks5,
            Network::Tcp,
        )
        .await
        .unwrap();
    assert_eq!(other, RouteAction::Proxy("PROXY".into()));
}
