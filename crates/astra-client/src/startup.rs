//! Per-user Windows sign-in startup, using a shortcut rather than Run's
//! 260-character command-line limit. Only an explicit settings change writes it.
use crate::windows::Context;
use anyhow::{Context as _, Result};
use astra_platform::client_os::shortcut;
use sha2::{Digest, Sha256};
use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

type Target = Option<(PathBuf, Option<String>)>;

/// Cheap enough for opening Settings: never creates a COM object or files.
pub fn enabled(context: &Context) -> Result<bool> {
    let path = shortcut::startup_directory()?
        .join(shortcut_name(context, &crate::protocol::target()));
    shortcut_exists(&path)
}

pub fn set_enabled(context: &Context, enabled: bool, silent: bool) -> Result<()> {
    let target = crate::protocol::target();
    let path = shortcut::startup_directory()?.join(shortcut_name(context, &target));
    if !enabled {
        return match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).context("Remove Windows sign-in shortcut"),
        };
    }

    // Build outside the Startup folder, then atomically publish a complete link.
    // A failed COM operation leaves any previously working shortcut untouched.
    let temporary = TemporaryShortcut::new(&context.home)?;
    let args = arguments(context, &target, silent)?;
    shortcut::create_shortcut(
        &temporary.path(),
        &context.executable,
        &args,
        "Astra TUI - start at Windows sign-in",
    )?;
    let bytes = std::fs::read(temporary.path()).context("Read Windows sign-in shortcut")?;
    anyhow::ensure!(
        !bytes.is_empty(),
        "Windows created an empty sign-in shortcut"
    );
    std::fs::create_dir_all(path.parent().context("Missing Startup directory")?)?;
    astra_platform::storage::atomic_write_default(&path, &bytes)
        .context("Save Windows sign-in shortcut")
}

fn shortcut_exists(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.is_file() && !metadata.file_type().is_symlink()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).context("Inspect Windows sign-in shortcut"),
    }
}

fn shortcut_name(context: &Context, target: &Target) -> String {
    let mut hash = Sha256::new();
    let mut add = |value: &OsStr| {
        hash.update(shortcut::wide_bytes(value));
        hash.update(0u16.to_le_bytes());
    };
    add(&shortcut::shell_path(&context.home));
    // New release directories replace the existing entry, rather than adding a
    // second login window. The client and server frontends remain independent.
    add(context.executable.file_name().unwrap_or_default());
    if let Some((endpoint, agent)) = target {
        add(&shortcut::shell_path(endpoint));
        add(OsStr::new(agent.as_deref().unwrap_or_default()));
    }
    let digest = format!("{:x}", hash.finalize());
    format!("Astra TUI {}.lnk", &digest[..32])
}

fn arguments(context: &Context, target: &Target, silent: bool) -> Result<OsString> {
    let mut args = vec![
        OsString::from("--state-dir"),
        shortcut::shell_path(&std::path::absolute(&context.home)?),
        OsString::from("--config-dir"),
        shortcut::shell_path(&std::path::absolute(&context.config)?),
        OsString::from("--bin-dir"),
        shortcut::shell_path(&std::path::absolute(&context.bin)?),
    ];
    if silent {
        args.push(OsString::from("--silent"));
    } else if !context.graphical() {
        args.push(OsString::from("--native-console"));
    }
    if let Some((endpoint, agent)) = target {
        args.extend([
            OsString::from("--endpoint"),
            shortcut::shell_path(&std::path::absolute(endpoint)?),
        ]);
        if let Some(agent) = agent {
            args.extend([OsString::from("--agent"), agent.into()]);
        }
    }
    // No --lang, --view or --window-id: use saved preferences and the primary
    // window's session, not the page/language of the window toggling this option.
    shortcut::quote_arguments(&args)
}

pub fn quote_arguments(args: &[OsString]) -> Result<OsString> {
    shortcut::quote_arguments(args)
}

struct TemporaryShortcut(PathBuf);
impl TemporaryShortcut {
    fn new(parent: &Path) -> Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!(
            ".startup-{}-{}-{}",
            std::process::id(),
            astra_ipc::progress::now_ms(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        );
        let directory = parent.join(name);
        std::fs::create_dir(&directory).context("Prepare Windows sign-in shortcut")?;
        Ok(Self(directory))
    }
    fn path(&self) -> PathBuf {
        self.0.join("startup.lnk")
    }
}
impl Drop for TemporaryShortcut {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.path());
        let _ = std::fs::remove_dir(&self.0);
    }
}

#[cfg(test)]
#[path = "test/startup_test.rs"]
mod tests;
