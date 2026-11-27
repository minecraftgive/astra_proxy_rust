//! Configuration-node import and export intent, shared by every frontend.
use anyhow::Result;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferAction {
    Previous,
    Next,
    First,
    Last,
    PagePrevious,
    PageNext,
    Toggle,
    ToggleAll,
    ToggleIndex(usize),
    SetCursor(usize),
    SetDestination(bool),
    SwitchDestination,
    Confirm,
    Cancel,
}

pub fn export_path(input: &str, directory: &std::path::Path, share: bool) -> Result<PathBuf> {
    let mut path = crate::app::editor::import::path(input, directory)?;
    if path.is_dir()
        || (!path.is_file() && path.extension().is_none())
        || input.trim_end_matches(['\'', '"']).ends_with(['/', '\\'])
    {
        path.push(if share { "nodes.txt" } else { "nodes.toml" });
    }
    Ok(path)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerKind {
    Export,
    Import,
}

pub struct Picker {
    pub items: Vec<String>,
    pub cursor: usize,
    pub title: String,
    pub warnings: String,
    pub kind: PickerKind,
}
