use super::*;

#[test]
fn unreadable_session_falls_back_to_recovery_without_overwriting_file() {
    let id = std::process::id();
    let path = std::env::temp_dir().join(format!("astra-invalid-session-{id}.json"));
    let invalid = b"{\"session_version\":999,\"drafts\":{\"important\":\"retained\"}}";
    std::fs::write(&path, invalid).unwrap();
    assert!(restore_session(&path).recovery.is_some());
    assert_eq!(std::fs::read(&path).unwrap(), invalid);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn checkpoint_retains_draft_input_page_and_window_identity() {
    let mut ui = Ui::new(Session::default());
    ui.page = shell::PROFILES;
    ui.kind = Kind::Core;
    ui.editor = Some(Editor::new("rules".into(), "# unsaved\n".into()).with_kind(Kind::Core));
    ui.prompt = Some(Prompt::Import);
    ui.input = "unfinished package path".into();
    ui.input_cursor = 8;
    let id = std::process::id();
    let path = std::env::temp_dir().join(format!("astra-checkpoint-session-{id}.json"));
    assert!(ui.checkpoint(&path));
    let restored = Session::load(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(restored.editor.as_ref().unwrap().text(), "# unsaved\n");
    assert_eq!(restored.input, "unfinished package path");
    assert_eq!(restored.input_cursor, 8);
    assert_eq!(restored.drafts.len(), 1);
}

#[test]
fn error_exit_attempts_both_cleanup_steps_and_preserves_original_failure() {
    let calls = std::cell::RefCell::new(Vec::new());
    let result = finish_session(
        Err(anyhow::anyhow!("draw failed")),
        || {
            calls.borrow_mut().push("checkpoint");
            anyhow::bail!("disk full")
        },
        || {
            calls.borrow_mut().push("restore");
            anyhow::bail!("terminal closed")
        },
    );
    assert_eq!(*calls.borrow(), ["checkpoint", "restore"]);
    let text = result.unwrap_err().to_string();
    assert!(
        text.contains("draw failed")
            && text.contains("disk full")
            && text.contains("terminal closed")
    );
}
#[test]
fn clean_exit_checkpoints_before_restoring_terminal() {
    let calls = std::cell::RefCell::new(Vec::new());
    finish_session(
        Ok(()),
        || {
            calls.borrow_mut().push("checkpoint");
            Ok(())
        },
        || {
            calls.borrow_mut().push("restore");
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(*calls.borrow(), ["checkpoint", "restore"]);
}
