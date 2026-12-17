use super::*;
use crate::management::v2::{Command, Hello, Query, Request, RequestBody, Response, ResponseBody};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::{
    io::AsyncWriteExt,
    task::JoinSet,
    time::{sleep, timeout, Duration},
};

fn test_socket_path(prefix: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "astra-amv3-{prefix}-{}-{}",
        std::process::id(),
        astra_platform::platform::executable("t")
    ));
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let unique = dir.with_extension(format!("{}", COUNTER.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&unique);
    std::fs::create_dir_all(&unique).unwrap();
    let sock = unique.join("mgmt.sock");
    (unique, sock)
}

#[tokio::test]
async fn amv3_header_layout_and_roundtrip() {
    let event = PushEvent::InstancesUpdated {
        cursor: 42,
        instances_json: r#"[{"name":"alpha"}]"#.into(),
    };
    let encoded = encode_bincode_frame(FrameKind::PushEvent, 0x1234, 0x0000_0007, &event).unwrap();
    assert_eq!(&encoded[0..4], b"AMV3");
    assert_eq!(encoded[4], FrameKind::PushEvent as u8);
    assert_eq!(encoded[5], Codec::Bincode as u8);
    assert_eq!(&encoded[6..8], &0x1234u16.to_be_bytes());
    assert_eq!(&encoded[8..12], &7u32.to_be_bytes());
    let payload_len = u32::from_be_bytes([encoded[12], encoded[13], encoded[14], encoded[15]]) as usize;
    assert_eq!(HEADER_LEN + payload_len, encoded.len());

    let mut slice = encoded.as_slice();
    let decoded = read_frame(&mut slice).await.unwrap().unwrap();
    assert_eq!(decoded.header.kind, FrameKind::PushEvent);
    assert_eq!(decoded.header.codec, Codec::Bincode);
    assert_eq!(decoded.header.flags, 0x1234);
    assert_eq!(decoded.header.stream_id, 7);
    assert_eq!(decoded.header.len as usize, payload_len);
    let roundtrip: PushEvent = bincode::deserialize(&decoded.payload).unwrap();
    assert_eq!(roundtrip, event);

    // Clean EOF after last frame returns Ok(None).
    assert!(read_frame(&mut slice).await.unwrap().is_none());

    // After-magic helper decodes the same frame cleanly.
    let mut after_magic = &encoded[4..];
    let decoded2 = read_frame_after_magic(&mut after_magic).await.unwrap();
    assert_eq!(decoded2, decoded);
}

#[tokio::test]
async fn amv3_rejects_oversized_and_truncated_frames() {
    let oversized = vec![0u8; MAX_FRAME_BYTES + 1];
    assert!(encode_frame(FrameKind::RpcRequest, Codec::Json, 0, 1, &oversized).is_err());

    let truncated = b"AM";
    let err = read_frame(&mut truncated.as_slice()).await.unwrap_err();
    assert_eq!(
        err.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::UnexpectedEof
    );

    let bad_magic = b"AMV2\x01\x02\x00\x00\x00\x00\x00\x01\x00\x00\x00\x00";
    assert!(read_frame(&mut bad_magic.as_slice()).await.is_err());
}

#[tokio::test]
async fn multiplexed_out_of_order_rpcs_and_push_events_over_single_socket() {
    let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
    let client = Amv3Client::from_stream(PathBuf::from("in-memory"), client_stream);

    // Mock AMV3 server that intentionally delays earlier stream_ids so responses arrive out of order.
    let server = tokio::spawn(async move {
        let (mut reader, mut writer) = tokio::io::split(server_stream);
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(64);
        let writer_task = tokio::spawn(async move {
            while let Some(bytes) = rx.recv().await {
                if writer.write_all(&bytes).await.is_err() {
                    break;
                }
                let _ = writer.flush().await;
            }
        });

        while let Ok(Some(frame)) = read_frame(&mut reader).await {
            let tx = tx.clone();
            match frame.header.kind {
                FrameKind::Ping => {
                    let pong = encode_frame(
                        FrameKind::Pong,
                        Codec::Bincode,
                        0,
                        frame.header.stream_id,
                        &frame.payload,
                    )
                    .unwrap();
                    let _ = tx.send(pong).await;
                }
                FrameKind::RpcRequest => {
                    let req: Request = serde_json::from_slice(&frame.payload).unwrap();
                    let stream_id = frame.header.stream_id;
                    tokio::spawn(async move {
                        let delay_ms = if req.id.ends_with("-0") { 30 } else { 2 };
                        sleep(Duration::from_millis(delay_ms)).await;
                        let resp = Response::success(
                            req.id.clone(),
                            ResponseBody::Hello(Hello {
                                version: VERSION,
                                role: format!("reply-for-{}", req.id),
                                epoch: "test".into(),
                                build_id: "0.1.0".into(),
                            }),
                        );
                        let bytes =
                            encode_json_frame(FrameKind::RpcResponse, 0, stream_id, &resp).unwrap();
                        let _ = tx.send(bytes).await;
                    });
                }
                FrameKind::Subscribe => {
                    let stream_id = frame.header.stream_id;
                    let push = PushEvent::InstancesUpdated {
                        cursor: 9,
                        instances_json: r#"[{"name":"pushed"}]"#.into(),
                    };
                    let bytes =
                        encode_bincode_frame(FrameKind::PushEvent, 0, stream_id, &push).unwrap();
                    let _ = tx.send(bytes).await;
                }
                FrameKind::Unsubscribe => {}
                _ => {}
            }
        }
        drop(tx);
        let _ = writer_task.await;
    });

    client.ping().await.unwrap();

    let mut sub = client.subscribe(0).await.unwrap();
    let pushed = timeout(Duration::from_secs(2), sub.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        pushed,
        PushEvent::InstancesUpdated {
            cursor: 9,
            instances_json: r#"[{"name":"pushed"}]"#.into(),
        }
    );

    let mut set = JoinSet::new();
    for idx in 0..16 {
        let c = client.clone();
        set.spawn(async move {
            let id = format!("req-{idx}");
            let resp = c
                .request(Request::new(id.clone(), RequestBody::Query(Query::Hello)))
                .await
                .unwrap();
            assert_eq!(resp.id, id);
            match resp.result.unwrap() {
                ResponseBody::Hello(h) => assert_eq!(h.role, format!("reply-for-{id}")),
                other => panic!("unexpected response: {other:?}"),
            }
        });
    }
    while let Some(res) = set.join_next().await {
        res.unwrap();
    }

    drop(sub);
    drop(client);
    let _ = timeout(Duration::from_secs(2), server).await;
}

#[tokio::test]
async fn request_pooled_falls_back_to_amv2_on_legacy_server_without_double_execute() {
    let (dir, endpoint) = test_socket_path("legacy-v2");
    let listener = astra_platform::platform::bind_listener(&endpoint).unwrap();
    let execute_hits = Arc::new(AtomicUsize::new(0));
    let hits_ref = execute_hits.clone();

    // Legacy AMV2-only server: closes socket immediately if magic != b"AMV2".
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let hits = hits_ref.clone();
            tokio::spawn(async move {
                let Ok(req) =
                    crate::management::client::receive::<_, Request>(&mut stream).await
                else {
                    return;
                };
                if matches!(req.body, RequestBody::Execute { .. }) {
                    hits.fetch_add(1, Ordering::SeqCst);
                }
                let resp = Response::success(
                    req.id,
                    ResponseBody::Done {
                        message: "legacy-ok".into(),
                    },
                );
                let _ = crate::management::client::send(&mut stream, &resp).await;
            });
        }
    });

    // Execute first on a cold endpoint: handshake detects AMV2-only server and falls back safely.
    let exec_resp = request_pooled(
        &endpoint,
        Request::new(
            "exec-1",
            RequestBody::Execute {
                operation_id: "op-1".into(),
                command: Command::Validate {
                    instance: "demo".into(),
                },
            },
        ),
    )
    .await
    .unwrap();
    assert!(matches!(
        exec_resp.result.unwrap(),
        ResponseBody::Done { ref message } if message == "legacy-ok"
    ));
    assert_eq!(execute_hits.load(Ordering::SeqCst), 1);

    // Subsequent Query also succeeds via AMV2 fallback.
    let query_resp = request_pooled(
        &endpoint,
        Request::new("q-1", RequestBody::Query(Query::Hello)),
    )
    .await
    .unwrap();
    assert!(matches!(query_resp.result.unwrap(), ResponseBody::Done { .. }));

    evict_endpoint(&endpoint).await;
    server.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn request_pooled_retries_query_once_on_broken_pipe_but_never_retries_written_execute() {
    let (dir, endpoint) = test_socket_path("retry-policy");
    let listener = astra_platform::platform::bind_listener(&endpoint).unwrap();
    let execute_seen = Arc::new(AtomicUsize::new(0));
    let query_seen = Arc::new(AtomicUsize::new(0));
    let exec_ref = execute_seen.clone();
    let query_ref = query_seen.clone();

    // Server accepts AMV3 Ping/Pong, then drops the socket after reading the 1st Query
    // (succeeding on the 2nd Query) and drops the socket after reading the 1st Execute.
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let exec_ref = exec_ref.clone();
            let query_ref = query_ref.clone();
            tokio::spawn(async move {
                while let Ok(Some(frame)) = read_frame(&mut stream).await {
                    match frame.header.kind {
                        FrameKind::Ping => {
                            let pong = encode_frame(
                                FrameKind::Pong,
                                Codec::Bincode,
                                0,
                                frame.header.stream_id,
                                &[],
                            )
                            .unwrap();
                            if stream.write_all(&pong).await.is_err() {
                                break;
                            }
                            let _ = stream.flush().await;
                        }
                        FrameKind::RpcRequest => {
                            let req: Request = serde_json::from_slice(&frame.payload).unwrap();
                            match req.body {
                                RequestBody::Query(_) => {
                                    let n = query_ref.fetch_add(1, Ordering::SeqCst);
                                    if n == 0 {
                                        // Simulate broken pipe mid-query on first attempt.
                                        return;
                                    }
                                    let resp = Response::success(
                                        req.id,
                                        ResponseBody::Done {
                                            message: "query-recovered".into(),
                                        },
                                    );
                                    let bytes = encode_json_frame(
                                        FrameKind::RpcResponse,
                                        0,
                                        frame.header.stream_id,
                                        &resp,
                                    )
                                    .unwrap();
                                    let _ = stream.write_all(&bytes).await;
                                    let _ = stream.flush().await;
                                }
                                RequestBody::Execute { .. } => {
                                    exec_ref.fetch_add(1, Ordering::SeqCst);
                                    // Drop connection AFTER receiving Execute bytes.
                                    return;
                                }
                                RequestBody::Local(_) => return,
                            }
                        }
                        _ => {}
                    }
                }
            });
        }
    });

    // 1. Read-only Query transparently reconnects once and succeeds.
    let q = request_pooled(
        &endpoint,
        Request::new("q-retry", RequestBody::Query(Query::Hello)),
    )
    .await
    .unwrap();
    assert!(matches!(
        q.result.unwrap(),
        ResponseBody::Done { ref message } if message == "query-recovered"
    ));
    assert_eq!(query_seen.load(Ordering::SeqCst), 2);

    // 2. Execute fails immediately after bytes are written and is NEVER double-retried.
    let exec_err = request_pooled(
        &endpoint,
        Request::new(
            "exec-no-retry",
            RequestBody::Execute {
                operation_id: "op-no-retry".into(),
                command: Command::Validate {
                    instance: "demo".into(),
                },
            },
        ),
    )
    .await;
    assert!(exec_err.is_err());
    assert_eq!(
        execute_seen.load(Ordering::SeqCst),
        1,
        "Execute must never be retried once written"
    );

    evict_endpoint(&endpoint).await;
    server.abort();
    let _ = std::fs::remove_dir_all(&dir);
}
