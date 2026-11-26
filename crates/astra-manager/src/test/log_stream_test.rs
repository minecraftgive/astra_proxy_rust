use super::*;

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
