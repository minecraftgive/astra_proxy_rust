//! Cross-privilege cursor/session/filter log reader over `<state_dir>/logs/<source>/<session>.log` and `manager.log`.
use super::*;
use astra_ipc::management::v2::{ErrorCode, LogChunkReply, LogCursor, LogSessionInfo};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

const DEFAULT_LIMIT: usize = 64 * 1024;
const MAX_LIMIT: usize = 512 * 1024;

enum LogTarget {
    Sessions { dir_source: String },
    SingleFile(PathBuf),
}

fn resolve_log_target(
    state_dir: &Path,
    registry: &crate::registry::Registry,
    source: &str,
) -> Result<LogTarget> {
    if source == "@manager" || source == "manager" || source == "manager.log" {
        if !astra_platform::log_sessions::list(state_dir, "manager").is_empty() {
            return Ok(LogTarget::Sessions {
                dir_source: "manager".to_owned(),
            });
        }
        let direct = state_dir.join("manager.log");
        if direct.is_file() {
            return Ok(LogTarget::SingleFile(direct));
        }
        return Ok(LogTarget::Sessions {
            dir_source: "tui".to_owned(),
        });
    }
    if let Some(mapped) = astra_platform::tui_log::source_name(source) {
        return Ok(LogTarget::Sessions {
            dir_source: mapped.to_owned(),
        });
    }
    anyhow::ensure!(
        !source.is_empty()
            && !source.starts_with('@')
            && source != "."
            && source != ".."
            && !source.contains(['/', '\\', '\0']),
        crate::error::message(ErrorCode::InvalidRequest, "Invalid log source")
    );
    let resolved = registry.resolve(source)?;
    Ok(LogTarget::Sessions {
        dir_source: resolved,
    })
}

pub(super) fn read_log_chunk(
    state_dir: &Path,
    registry: &crate::registry::Registry,
    source: &str,
    session: Option<&str>,
    cursor: Option<LogCursor>,
    limit_bytes: Option<usize>,
    filter: Option<&str>,
) -> Result<LogChunkReply> {
    let target = resolve_log_target(state_dir, registry, source)?;
    let (file_path, sessions): (Option<PathBuf>, Vec<LogSessionInfo>) = match &target {
        LogTarget::SingleFile(path) => {
            let meta = std::fs::symlink_metadata(path).ok();
            let size = meta.as_ref().map_or(0, |m| m.len());
            let info = LogSessionInfo {
                id: "manager.log".into(),
                started_ms: 0,
                size,
                current: true,
            };
            if let Some(requested) = session {
                if requested != "manager.log" {
                    return Err(crate::error::message(
                        ErrorCode::NotFound,
                        format!("Log session {requested:?} not found"),
                    ));
                }
            }
            (Some(path.clone()), vec![info])
        }
        LogTarget::Sessions { dir_source } => {
            let listed = astra_platform::log_sessions::list(state_dir, dir_source);
            let selected_path = match session {
                Some(id) => {
                    let path = astra_platform::log_sessions::resolve(state_dir, dir_source, id)
                        .ok_or_else(|| {
                            crate::error::message(
                                ErrorCode::NotFound,
                                format!("Log session {id:?} not found"),
                            )
                        })?;
                    Some(path)
                }
                None => astra_platform::log_sessions::current(state_dir, dir_source),
            };
            let sessions = listed
                .into_iter()
                .map(|s| LogSessionInfo {
                    current: selected_path.as_ref().is_some_and(|p| *p == s.path),
                    id: s.id,
                    started_ms: s.started_ms,
                    size: s.size,
                })
                .collect();
            (selected_path, sessions)
        }
    };

    let Some(path) = file_path else {
        return Ok(LogChunkReply {
            waiting: true,
            sessions,
            ..Default::default()
        });
    };

    let meta = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LogChunkReply {
                waiting: true,
                sessions,
                ..Default::default()
            });
        }
        Err(e) => return Err(e.into()),
    };
    anyhow::ensure!(
        meta.is_file() && !meta.file_type().is_symlink(),
        crate::error::message(ErrorCode::InvalidRequest, "Log path must be a regular file")
    );

    let mut file = File::open(&path)?;
    let file_len = file.metadata()?.len();
    let (device, inode) = astra_platform::platform::file_identity_sync(&file)?;
    let limit = limit_bytes.unwrap_or(DEFAULT_LIMIT).clamp(1024, MAX_LIMIT);

    let (start_offset, reset, skip_prefix) = match cursor {
        None => {
            let start = file_len.saturating_sub(limit as u64);
            (start, false, start > 0)
        }
        Some(prev) => {
            if prev.device != device || prev.inode != inode || prev.offset > file_len {
                (0, true, false)
            } else {
                (prev.offset, false, false)
            }
        }
    };

    file.seek(SeekFrom::Start(start_offset))?;
    let mut buf = Vec::new();
    file.take(limit as u64).read_to_end(&mut buf)?;
    let next_offset = start_offset + buf.len() as u64;
    let more = next_offset < file_len;

    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if skip_prefix {
        if let Some(pos) = text.find('\n') {
            text = text[pos + 1..].to_owned();
        } else {
            text.clear();
        }
    }

    if let Some(needle) = filter.map(str::trim).filter(|s| !s.is_empty()) {
        let needle_lower = needle.to_ascii_lowercase();
        let mut filtered = String::new();
        for line in text.lines() {
            if line.to_ascii_lowercase().contains(&needle_lower) {
                filtered.push_str(line);
                filtered.push('\n');
            }
        }
        text = filtered;
    }

    Ok(LogChunkReply {
        waiting: false,
        text,
        cursor: Some(LogCursor {
            device,
            inode,
            offset: next_offset,
        }),
        reset,
        skip_prefix,
        more,
        sessions,
    })
}
