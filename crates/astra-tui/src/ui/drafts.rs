//! Draft retention lives inside the active client session; files hold no session state.
use super::*;

impl Ui {
    pub(super) fn open_draft(&mut self, name: &str) -> bool {
        if let Some(editor) = self.editor.as_ref().filter(|e| e.name == name) {
            let _ = editor;
            return true;
        }
        self.client.suspend_editor();
        let Some(draft) = self
            .drafts
            .values()
            .find(|d| d.editor.name == name)
            .cloned()
        else {
            return false;
        };
        self.kind = draft.kind;
        self.editor = Some(draft.editor);
        self.apply_pending_search();
        true
    }
}
