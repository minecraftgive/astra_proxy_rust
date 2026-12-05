use crate::app::editor::editor::Editor;
use std::path::PathBuf;

#[derive(Clone)]
pub struct Draft {
    pub path: PathBuf,
    pub editor: Editor,
    pub conflict: bool,
    /// Disk contents observed on restore, kept only when an external change conflicts.
    pub observed_disk: Option<String>,
}
