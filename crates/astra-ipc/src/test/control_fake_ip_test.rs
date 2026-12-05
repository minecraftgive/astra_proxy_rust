use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

fn identity_value() -> Identity {
    astra_platform::lifecycle::identity(None).unwrap()
}
fn path() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    std::env::temp_dir().join(format!(
        "acap-{}-{}.sock",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ))
}

#[test]
fn identity_roundtrips_via_bincode_and_json_and_preserves_enum_tags() {
    let value = identity_value();
    let encoded = bincode::serialize(&value).unwrap();
    let decoded: Identity = bincode::deserialize(&encoded).unwrap();
    assert_eq!(decoded, value);
    assert_eq!(decoded.version, 1);

    let json = serde_json::to_vec(&value).unwrap();
    let decoded_json: Identity = serde_json::from_slice(&json).unwrap();
    assert_eq!(decoded_json, value);

    // Prior binary enum tags do not move when variants remain stable.
    assert_eq!(
        &bincode::serialize(&Command::Identity).unwrap()[..4],
        &10u32.to_le_bytes()
    );
    assert_eq!(
        &bincode::serialize(&Command::Monitor).unwrap()[..4],
        &13u32.to_le_bytes()
    );
    assert_eq!(
        &bincode::serialize(&Response::Identity(value)).unwrap()[..4],
        &4u32.to_le_bytes()
    );
}

#[tokio::test]
async fn identity_validates_api_version_and_serves_standard_bincode() {
    let endpoint = path();
    let control = Control::bind(Some(endpoint.clone())).unwrap();
    let server = tokio::spawn(async move { control.shutdown().await.unwrap() });

    let live = identity(&endpoint).await.unwrap();
    assert_eq!(live.version, 1);
    assert_eq!(live.process.pid, std::process::id());

    let mut stream = astra_platform::platform::connect_trusted(&endpoint)
        .await
        .unwrap();
    crate::send(
        &mut stream,
        &Request {
            api_version: crate::API_VERSION + 1,
            expected_boot_id: None,
            command: Command::Identity,
        },
    )
    .await
    .unwrap();
    assert!(crate::receive_management::<Identity>(&mut stream)
        .await
        .is_err());

    request(&endpoint, Command::Stop).await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn lookup_is_bounded_and_bound_to_the_discovered_boot() {
    let endpoint = path();
    let calls = std::sync::Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let control = Control::bind(Some(endpoint.clone()))
        .unwrap()
        .with_fake_ip_lookup(move |addresses| {
            observed.fetch_add(1, Ordering::SeqCst);
            async move {
                Ok(addresses
                    .into_iter()
                    .map(|address| FakeIpMapping {
                        address,
                        domain: None,
                    })
                    .collect())
            }
        });
    let server = tokio::spawn(async move { control.shutdown().await.unwrap() });
    let addresses = vec!["198.18.0.2".parse().unwrap(); 64];
    let response = fake_ip_lookup(&endpoint, addresses.clone()).await.unwrap();
    assert!(
        matches!(response.outcome, FakeIpLookupOutcome::Mappings(values) if values.len() == 64 && values.iter().all(|v| v.domain.is_none()))
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        fake_ip_lookup(&endpoint, vec![addresses[0]; 65])
            .await
            .unwrap_err()
            .kind,
        FakeIpLookupErrorKind::InvalidRequest
    );
    // Server independently checks the bound, bypassing client validation.
    let response = rpc(
        &endpoint,
        Command::FakeIpLookup {
            expected_boot_id: astra_platform::lifecycle::boot_id().into(),
            addresses: vec![addresses[0]; 65],
        },
        1,
    )
    .await
    .unwrap();
    assert!(matches!(
        response,
        Response::FakeIpLookup(FakeIpLookupResponse {
            outcome: FakeIpLookupOutcome::InvalidRequest(_),
            ..
        })
    ));
    let response = rpc(
        &endpoint,
        Command::FakeIpLookup {
            expected_boot_id: "previous-boot".into(),
            addresses,
        },
        1,
    )
    .await
    .unwrap();
    assert!(matches!(
        response,
        Response::FakeIpLookup(FakeIpLookupResponse {
            outcome: FakeIpLookupOutcome::CoreChanged,
            ..
        })
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    request(&endpoint, Command::Stop).await.unwrap();
    server.await.unwrap();
}

#[test]
fn mismatched_responses_and_io_failures_are_classified() {
    let response = Response::Monitor(Err("unexpected".into()));
    assert_eq!(
        validate(response, "boot", &[]).unwrap_err().kind,
        FakeIpLookupErrorKind::Protocol
    );
    assert_eq!(
        io_error(io::Error::new(io::ErrorKind::InvalidData, "bad frame")).kind,
        FakeIpLookupErrorKind::Protocol
    );
    for kind in [
        io::ErrorKind::TimedOut,
        io::ErrorKind::ConnectionRefused,
        io::ErrorKind::UnexpectedEof,
    ] {
        assert_eq!(
            io_error(io::Error::new(kind, "I/O failure")).kind,
            FakeIpLookupErrorKind::Communication
        );
    }
    let response = Response::FakeIpLookup(FakeIpLookupResponse {
        version: 1,
        boot_id: "boot".into(),
        outcome: FakeIpLookupOutcome::Failed("missing handler".into()),
    });
    assert_eq!(
        validate(response, "boot", &[]).unwrap_err().kind,
        FakeIpLookupErrorKind::Core
    );
    let response = Response::FakeIpLookup(FakeIpLookupResponse {
        version: 1,
        boot_id: "changed".into(),
        outcome: FakeIpLookupOutcome::Mappings(vec![]),
    });
    assert_eq!(
        validate(response, "boot", &[]).unwrap_err().kind,
        FakeIpLookupErrorKind::Protocol
    );
}

#[tokio::test]
async fn malformed_or_mismatched_live_replies_remain_protocol_errors() {
    use tokio::io::AsyncWriteExt;
    for malformed in [false, true] {
        let endpoint = path();
        let listener = astra_platform::platform::bind_listener(&endpoint).unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request: Request = crate::receive(&mut stream).await.unwrap();
            assert!(matches!(request.command, Command::Identity));
            crate::send_management(&mut stream, &identity_value())
                .await
                .unwrap();
            drop(stream);
            let (mut stream, _) = listener.accept().await.unwrap();
            let request: Request = crate::receive(&mut stream).await.unwrap();
            assert!(matches!(request.command, Command::Session));
            crate::send_management(
                &mut stream,
                &crate::session::Event::<Response>::Ready(crate::API_VERSION),
            )
            .await
            .unwrap();
            let request: Request = crate::receive(&mut stream).await.unwrap();
            assert!(matches!(request.command, Command::FakeIpLookup { .. }));
            if malformed {
                stream.write_u32(4).await.unwrap();
                stream.write_all(&[255; 4]).await.unwrap();
            } else {
                crate::send_management(
                    &mut stream,
                    &crate::session::Event::Reply(Response::Monitor(Err("wrong response".into()))),
                )
                .await
                .unwrap();
            }
        });
        assert_eq!(
            fake_ip_lookup(&endpoint, vec![]).await.unwrap_err().kind,
            FakeIpLookupErrorKind::Protocol
        );
        server.await.unwrap();
    }
    assert_eq!(
        fake_ip_lookup(&path(), vec![]).await.unwrap_err().kind,
        FakeIpLookupErrorKind::Communication
    );
}
