use super::*;
pub(super) fn event(project: &str, path: &str, round: u8, time: u64, detail: Event) -> Event {
    Event::Project {
        project: ProjectContext {
            project_id: project.into(),
            path_id: path.into(),
            round,
            index: 1,
            sampled_at_ms: time.to_string(),
            comparison_requested: true,
        },
        detail: Box::new(detail),
    }
}
#[test]
fn topology_does_not_invent_routers_or_connected_adjacent_hops() {
    let mut collector = Collector::default();
    collector.observe(&event(
        "trace",
        "physical",
        1,
        1000,
        Event::Trace {
            seq: 1,
            sample: astra_model::network_path::TraceSample {
                hop: 3,
                probe: 1,
                address: None,
                rtt_ms: None,
                outcome: astra_model::network_path::PathOutcome::NoResponse,
                icmp_type: None,
                icmp_code: None,
                message: None,
            },
        },
    ));
    let report = collector.finish(false);
    assert!(report.findings.is_empty());
    assert_eq!(report.topology[0].edges[0].level, EvidenceLevel::Unknown);
    assert_eq!(report.topology[0].edges[0].from, "agent");
}

pub(super) fn context(interface: Option<&str>) -> DiagnosticContext {
    serde_json::from_value(serde_json::json!({
        "sampled_at_ms":"1000","running_core":null,"config_digest":"fixture-config","config_observation":"matched_running",
        "actual_egress":if let Some(name)=interface {serde_json::json!({"kind":"interface","name":name})} else {serde_json::json!({"kind":"system"})},
        "egress_source":"requested","config_used":false,"selection_chain":[],"effective_interface":interface,"interface_source":null,
        "probe_binary":{"name":"astra-manager","version":"test","compiled_at":"test","target":"test","profile":"test","rustc":"test","git_revision":null,"capability_process_id":1,"executable":null,"capabilities":[]}
    })).unwrap()
}
fn dns_sample(
    question: &str,
    server: &str,
    address: &str,
    project: &str,
    round: u8,
    time: u64,
) -> DnsSample {
    DnsSample {
        question: question.into(),
        server: server.into(),
        rcode: "NOERROR".into(),
        records: [address.to_owned()].into(),
        expected: 1,
        retained: 1,
        valid: true,
        truncated: false,
        evidence: vec![EvidenceRef {
            project_id: project.into(),
            path_id: project.into(),
            round,
            event_index: 1,
            sampled_at_ms: time.to_string(),
            source: "dns_response".into(),
        }],
    }
}
pub(super) fn dns_comparison() -> Collector {
    let mut c = Collector {
        comparison: true,
        ..Default::default()
    };
    for round in [1, 2] {
        for (id, server, answer) in [
            ("a", "127.0.0.1:53", "192.0.2.1"),
            ("b", "127.0.0.2:53", "192.0.2.2"),
        ] {
            c.projects.insert(
                (id.into(), round),
                Project {
                    context: Some(context(None)),
                    complete: true,
                    dns: [(
                        1,
                        dns_sample(
                            "same.test/A",
                            server,
                            answer,
                            id,
                            round,
                            1000 + 1000 * round as u64,
                        ),
                    )]
                    .into(),
                    ..Default::default()
                },
            );
        }
    }
    c
}
pub(super) fn count(report: AnalysisReport, kind: FindingKind) -> usize {
    report.findings.iter().filter(|f| f.kind == kind).count()
}
#[test]
fn dns_difference_requires_explicit_two_round_consent_same_question_and_window() {
    assert_eq!(
        count(dns_comparison().finish(false), FindingKind::DnsDifference),
        1
    );
    let mut c = dns_comparison();
    c.comparison = false;
    assert_eq!(count(c.finish(false), FindingKind::DnsDifference), 0);
    let mut c = dns_comparison();
    c.projects.remove(&("b".into(), 2));
    assert_eq!(count(c.finish(false), FindingKind::DnsDifference), 0);
    let mut c = dns_comparison();
    c.projects
        .get_mut(&("b".into(), 2))
        .unwrap()
        .dns
        .get_mut(&1)
        .unwrap()
        .records = ["192.0.2.1".into()].into();
    assert_eq!(count(c.finish(false), FindingKind::DnsDifference), 0);
    let mut c = dns_comparison();
    c.projects
        .get_mut(&("b".into(), 2))
        .unwrap()
        .dns
        .get_mut(&1)
        .unwrap()
        .question = "other.test/A".into();
    assert_eq!(count(c.finish(false), FindingKind::DnsDifference), 0);
    let mut c = dns_comparison();
    c.projects
        .get_mut(&("b".into(), 2))
        .unwrap()
        .dns
        .get_mut(&1)
        .unwrap()
        .evidence[0]
        .sampled_at_ms = "40000".into();
    assert_eq!(count(c.finish(false), FindingKind::DnsDifference), 0);
}
#[test]
fn incomplete_or_truncated_evidence_and_path_changes_do_not_create_dns_difference() {
    let mut c = dns_comparison();
    c.projects
        .get_mut(&("a".into(), 2))
        .unwrap()
        .dns
        .get_mut(&1)
        .unwrap()
        .truncated = true;
    assert_eq!(count(c.finish(false), FindingKind::DnsDifference), 0);
    let mut c = dns_comparison();
    c.projects
        .get_mut(&("a".into(), 2))
        .unwrap()
        .dns
        .get_mut(&1)
        .unwrap()
        .retained = 0;
    assert_eq!(count(c.finish(false), FindingKind::DnsDifference), 0);
    let mut c = dns_comparison();
    c.projects
        .get_mut(&("a".into(), 2))
        .unwrap()
        .context
        .as_mut()
        .unwrap()
        .config_digest = Some("reload".into());
    assert_eq!(count(c.finish(false), FindingKind::DnsDifference), 0);
    assert_eq!(
        count(dns_comparison().finish(true), FindingKind::DnsDifference),
        0
    );
}
#[test]
fn ipv4_ipv6_same_path_does_not_trigger_egress_difference() {
    let mut c = Collector::default();
    for (id, address) in [("v4", "192.0.2.1"), ("v6", "2001:db8::1")] {
        c.observe(&event(
            id,
            "same",
            1,
            1000,
            Event::Context(Box::new(context(None))),
        ));
        c.observe(&event(
            id,
            "same",
            1,
            1001,
            Event::PublicIp {
                seq: 1,
                address: address.into(),
                source: "https".into(),
                service: "fixture".into(),
            },
        ));
    }
    assert_eq!(
        count(c.finish(false), FindingKind::Ipv4Ipv6EgressDifference),
        0
    );
}
#[test]
fn proxy_plaintext_finding_requires_current_configuration_and_successful_protocol() {
    let fixture = |matched, connected| {
        let mut c = Collector::default();
        c.observe(&event(
            "p",
            "p",
            1,
            1000,
            Event::Policy(PathPolicy {
                protocol: "socks5".into(),
                encrypted: Some(false),
                certificate_verification: None,
                matched_running: matched,
                leaf_tag: Some("test".into()),
            }),
        ));
        if connected {
            c.observe(&event(
                "p",
                "p",
                1,
                1001,
                Event::Connection {
                    seq: 1,
                    purpose: "business_target".into(),
                    host: "test".into(),
                    address: None,
                    interface: None,
                    address_source: "remote_dns_unknown".into(),
                    family: None,
                },
            ));
        }
        c.finish(false)
    };
    assert_eq!(
        count(fixture(true, true), FindingKind::PlaintextProxySegment),
        1
    );
    assert_eq!(
        count(fixture(false, true), FindingKind::PlaintextProxySegment),
        0
    );
    assert_eq!(
        count(fixture(true, false), FindingKind::PlaintextProxySegment),
        0
    );
}
#[test]
fn topology_and_analysis_fit_one_report_page_with_explicit_truncation() {
    let mut c = Collector::default();
    for n in 0..300 {
        c.observe(&event(
            "p",
            "p",
            1,
            n,
            Event::Resolution {
                seq: 1,
                purpose: "business_target".into(),
                host: "x".repeat(1024),
                method: "explicit_resolver".into(),
                resolver: Some(format!("192.0.2.{}", n)),
                addresses: vec!["192.0.2.1:80".into()],
                interface: None,
            },
        ));
    }
    let report = c.finish(false);
    assert!(report.truncated);
    assert!(report.incomplete);
    assert!(serde_json::to_vec(&report).unwrap().len() <= 52 * 1024);
}

#[test]
fn encrypted_auxiliary_dns_is_never_classified_as_plaintext() {
    for resolver in [
        "dot://127.0.0.1:853",
        "tls://127.0.0.1:853",
        "https://resolver.test:443/[path omitted]",
    ] {
        let mut c = Collector::default();
        c.observe(&event(
            "tls",
            "p",
            1,
            1000,
            Event::Resolution {
                seq: 1,
                purpose: "business_target".into(),
                host: "same.test".into(),
                method: "explicit_resolver".into(),
                resolver: Some(resolver.into()),
                addresses: vec!["192.0.2.1:443".into()],
                interface: None,
            },
        ));
        assert_eq!(count(c.finish(false), FindingKind::PlaintextDns), 0);
    }
}
