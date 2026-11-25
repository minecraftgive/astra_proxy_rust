use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
static NEXT: AtomicUsize = AtomicUsize::new(0);
async fn data(client: &mut UnixStream) -> LogEvent {
    timeout(Duration::from_secs(3), async {
        loop {
            let event: LogEvent = astra_ipc::receive_management(client).await.unwrap();
            if matches!(&event,LogEvent::Data{bytes,..} if !bytes.is_empty()) {
                return event;
            }
        }
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn streams_new_bytes_resumes_and_detects_rotation_and_truncation() {
    let dir = std::env::temp_dir().join(format!(
        "astra-log-stream-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    tokio::fs::create_dir_all(&dir).await.unwrap();
    let path = dir.join("core.log");
    let (mut client, server) = astra_platform::platform::stream_pair().await.unwrap();
    let task = tokio::spawn(serve(server, path.clone(), None));
    assert!(matches!(
        astra_ipc::receive_management::<LogEvent>(&mut client)
            .await
            .unwrap(),
        LogEvent::Waiting
    ));
    tokio::fs::write(&path, b"INFO first\n").await.unwrap();
    let LogEvent::Data { bytes, cursor, .. } = data(&mut client).await else {
        unreachable!()
    };
    assert_eq!(bytes, b"INFO first\n");
    drop(client);
    timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    use tokio::io::AsyncWriteExt;
    let mut file = tokio::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .await
        .unwrap();
    file.write_all("DEBUG 中文\n".as_bytes()).await.unwrap();
    drop(file);
    let (mut client, server) = astra_platform::platform::stream_pair().await.unwrap();
    let task = tokio::spawn(serve(server, path.clone(), Some(cursor)));
    let LogEvent::Data { bytes, reset, .. } = data(&mut client).await else {
        unreachable!()
    };
    assert_eq!(bytes, "DEBUG 中文\n".as_bytes());
    assert!(!reset);
    tokio::fs::rename(&path, dir.join("old.log")).await.unwrap();
    tokio::fs::write(&path, b"WARN rotated\n").await.unwrap();
    let LogEvent::Data { bytes, reset, .. } = data(&mut client).await else {
        unreachable!()
    };
    assert_eq!(bytes, b"WARN rotated\n");
    assert!(reset);
    tokio::fs::write(&path, b"E\n").await.unwrap();
    let LogEvent::Data { bytes, reset, .. } = data(&mut client).await else {
        unreachable!()
    };
    assert_eq!(bytes, b"E\n");
    assert!(reset);
    drop(client);
    timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    tokio::fs::remove_dir_all(dir).await.unwrap();
}

#[tokio::test]
async fn current_session_switches_to_a_new_session_once_it_has_output() {
    let home = tempfile::tempdir().unwrap();
    let first = astra_platform::log_sessions::new_session(home.path(), "core").unwrap();
    tokio::fs::write(&first, b"INFO first session\n")
        .await
        .unwrap();
    let (mut client, server) = astra_platform::platform::stream_pair().await.unwrap();
    let task = tokio::spawn(serve(server, LogPath::current(home.path(), "core"), None));
    let LogEvent::Data { bytes, .. } = data(&mut client).await else {
        unreachable!()
    };
    assert_eq!(bytes, b"INFO first session\n");
    // A started but silent session keeps the previous one visible.
    let second = astra_platform::log_sessions::new_session(home.path(), "core").unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    tokio::fs::write(&second, b"INFO second session\n")
        .await
        .unwrap();
    let LogEvent::Data { bytes, reset, .. } = data(&mut client).await else {
        unreachable!()
    };
    assert_eq!(bytes, b"INFO second session\n");
    assert!(reset);
    drop(client);
    timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn first_open_reads_a_bounded_window_in_full_chunks() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("big.log");
    let line = b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcde\n";
    let lines = (INITIAL_WINDOW as usize * 2) / line.len();
    tokio::fs::write(&path, line.repeat(lines)).await.unwrap();
    let (mut client, server) = astra_platform::platform::stream_pair().await.unwrap();
    let task = tokio::spawn(serve(server, path, None));
    let LogEvent::Data {
        bytes,
        skip_prefix,
        cursor,
        ..
    } = data(&mut client).await
    else {
        unreachable!()
    };
    assert_eq!(bytes.len(), CHUNK);
    assert!(!skip_prefix);
    assert_eq!(
        cursor.offset,
        (line.len() * lines) as u64 - INITIAL_WINDOW + CHUNK as u64
    );
    drop(client);
    timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
}

#[test]
fn read_chunk_handles_missing_append_rotation_truncation_and_window() {
    use astra_ipc::management::v2::{ErrorCode, LogChunk as V2LogChunk, LogCursor as V2LogCursor};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("direct.log");

    // Missing file returns Waiting.
    assert!(matches!(
        read_chunk(&path, None).unwrap(),
        V2LogChunk::Waiting
    ));

    // Invalid cursor strings classify as InvalidRequest.
    let bad_cursor = V2LogCursor {
        device: "bad".into(),
        inode: "1".into(),
        offset: "0".into(),
    };
    assert!(matches!(
        crate::error::code(&read_chunk(&path, &bad_cursor).unwrap_err()),
        ErrorCode::InvalidRequest
    ));

    // First read on small file returns full bytes with reset = true, more = false.
    std::fs::write(&path, b"INFO first\n").unwrap();
    let V2LogChunk::Data {
        bytes,
        cursor,
        reset,
        skip_prefix,
        more,
    } = read_chunk(&path, None).unwrap()
    else {
        panic!("expected Data chunk");
    };
    assert_eq!(bytes, b"INFO first\n");
    assert!(reset);
    assert!(!skip_prefix);
    assert!(!more);

    // Caught-up read returns empty Data with reset = false.
    let V2LogChunk::Data {
        bytes,
        cursor: same_cursor,
        reset,
        skip_prefix,
        more,
    } = read_chunk(&path, &cursor).unwrap()
    else {
        panic!("expected Data chunk");
    };
    assert!(bytes.is_empty());
    assert!(!reset);
    assert!(!skip_prefix);
    assert!(!more);
    assert_eq!(same_cursor.offset, cursor.offset);

    // Incremental append reads only appended bytes.
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    f.write_all("DEBUG 中文\n".as_bytes()).unwrap();
    drop(f);
    let V2LogChunk::Data {
        bytes,
        cursor: cursor2,
        reset,
        more,
        ..
    } = read_chunk(&path, &cursor).unwrap()
    else {
        panic!("expected Data chunk");
    };
    assert_eq!(bytes, "DEBUG 中文\n".as_bytes());
    assert!(!reset);
    assert!(!more);

    // Rotation resets cursor to offset 0 of the new file.
    std::fs::rename(&path, dir.path().join("direct.old.log")).unwrap();
    std::fs::write(&path, b"WARN rotated\n").unwrap();
    let V2LogChunk::Data {
        bytes,
        cursor: cursor3,
        reset,
        more,
        ..
    } = read_chunk(&path, &cursor2).unwrap()
    else {
        panic!("expected Data chunk");
    };
    assert_eq!(bytes, b"WARN rotated\n");
    assert!(reset);
    assert!(!more);

    // Truncation resets cursor to 0.
    std::fs::write(&path, b"E\n").unwrap();
    let V2LogChunk::Data {
        bytes, reset, more, ..
    } = read_chunk(&path, &cursor3).unwrap()
    else {
        panic!("expected Data chunk");
    };
    assert_eq!(bytes, b"E\n");
    assert!(reset);
    assert!(!more);

    // First read on large file respects INITIAL_WINDOW, CHUNK, skip_prefix, and more.
    let big_path = dir.path().join("big.log");
    let line = b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcde\n";
    let lines = (INITIAL_WINDOW as usize * 2) / line.len();
    std::fs::write(&big_path, line.repeat(lines)).unwrap();
    let V2LogChunk::Data {
        bytes,
        skip_prefix,
        cursor: big_cursor,
        more,
        ..
    } = read_chunk(&big_path, None).unwrap()
    else {
        panic!("expected Data chunk");
    };
    assert_eq!(bytes.len(), CHUNK);
    assert!(!skip_prefix);
    assert!(more);
    assert_eq!(
        big_cursor.offset,
        ((line.len() * lines) as u64 - INITIAL_WINDOW + CHUNK as u64).to_string()
    );
}
