use super::*;

fn request(egress: Egress, probe: Probe) -> Request {
    Request {
        config: String::new(),
        egress,
        probe,
        count: 2,
        interval_ms: 0,
        timeout_ms: 2000,
    }
}

#[test]
fn server_forms_and_record_types_parse() {
    assert_eq!(
        parse_server("").unwrap(),
        (Transport::Udp, false, "1.1.1.1".into(), 53)
    );
    assert_eq!(
        parse_server("tls://dns.google").unwrap(),
        (Transport::Tls, true, "dns.google".into(), 853)
    );
    assert_eq!(
        parse_server("tcp://[2001:db8::1]:5353").unwrap(),
        (Transport::Tcp, true, "2001:db8::1".into(), 5353)
    );
    assert_eq!(
        parse_server("2001:db8::1").unwrap(),
        (Transport::Udp, false, "2001:db8::1".into(), 53)
    );
    assert!(parse_server("https://dns.google").is_err());
    assert_eq!(record_type("aaaa").unwrap(), RecordType::AAAA);
    assert!(record_type("NOPE").is_err());
}

#[test]
fn request_validation_checks_bounds_and_probe_fields() {
    let valid = request(
        Egress::System,
        Probe::Tcp {
            host: "127.0.0.1".into(),
            port: 443,
        },
    );
    assert!(validate(&valid).is_ok());

    let mut zero_count = valid.clone();
    zero_count.count = 0;
    assert!(validate(&zero_count).is_err());

    let bad_port = request(
        Egress::System,
        Probe::Tcp {
            host: "127.0.0.1".into(),
            port: 0,
        },
    );
    assert!(validate(&bad_port).is_err());
}
