use super::*;
use crate::protocol::updates;
use astra_update::{ImportOptions, ReleaseFile, ReleaseManifest, ReleaseStore, TARGET};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf};

struct Fixture {
    directory: PathBuf,
    parent: PathBuf,
    store: ReleaseStore,
    context: windows::Context,
}
impl Fixture {
    fn new(server_frontend: bool) -> Self {
        static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let parent = fs::canonicalize(std::env::temp_dir()).unwrap();
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sequence = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let directory = parent.join(format!(
            "astra-self-update-{}-{nonce}-{sequence}",
            std::process::id()
        ));
        let source = directory.join("source package");
        let bundle = directory.join("old bundle");
        fs::create_dir_all(&source).unwrap();
        fs::create_dir(&bundle).unwrap();
        let mut manifest = ReleaseManifest {
            schema_version: 1,
            role: Default::default(),
            release_id: "new-release".into(),
            target: TARGET.into(),
            components: Default::default(),
            files: Vec::new(),
            profile: None,
            mode: None,
            cargo_profile: None,
        };
        let mut components = vec![
            "astra-proxy",
            "astra-rule",
            "astra-tui",
            "astra-host",
            "astra-manager",
            "astra-convert",
        ];
        if cfg!(windows) {
            components.push("astra-service");
        }
        if server_frontend {
            components.push("astra-server-tui");
        }
        for component in components {
            let filename = astra_platform::platform::executable(component);
            fs::write(source.join(&filename), b"fixture").unwrap();
            fs::write(bundle.join(&filename), b"previous").unwrap();
            manifest.components.insert(component.into(), "0.2.0".into());
            manifest.files.push(ReleaseFile {
                path: filename,
                size: 7,
                sha256: format!("{:x}", Sha256::digest(b"fixture")),
            });
        }
        fs::write(
            source.join(astra_update::MANIFEST_FILE),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        let home = directory.join("state");
        let store = ReleaseStore::new(&home);
        store.import(source, &ImportOptions::default()).unwrap();
        store.commit_current("new-release").unwrap();
        let context = windows::Context {
            executable: bundle.join(astra_platform::platform::executable("astra-tui")),
            home,
            config: directory.join("config"),
            bin: bundle,
            language: crate::i18n::Language::Traditional,
        };
        Self {
            directory,
            parent,
            store,
            context,
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if let Ok(directory) = fs::canonicalize(&self.directory) {
            assert_eq!(directory.parent(), Some(self.parent.as_path()));
            let _ = fs::remove_dir_all(directory);
        }
    }
}

#[test]
fn replacement_uses_verified_release_and_preserves_frontend_and_context() {
    let mut fixture = Fixture::new(true);
    for frontend in ["astra-tui", "astra-server-tui"] {
        fixture.context.executable = fixture
            .context
            .bin
            .join(astra_platform::platform::executable(frontend));
        let next = resolve(&fixture.context, "new-release").unwrap().unwrap();
        let expected = fs::canonicalize(fixture.store.release_dir("new-release").unwrap()).unwrap();
        assert_eq!(next.bin, expected);
        assert_eq!(
            next.executable,
            expected.join(astra_platform::platform::executable(frontend))
        );
        assert_eq!(next.home, fixture.context.home);
        assert_eq!(next.config, fixture.context.config);
        assert_eq!(next.language, fixture.context.language);
        assert!(resolve(&next, "new-release").unwrap().is_none());
    }
}

#[test]
fn resolution_rejects_stale_selection_and_corruption_in_any_component() {
    let fixture = Fixture::new(false);
    assert!(resolve(&fixture.context, "another-release").is_err());
    corrupt_payload(
        fixture
            .store
            .release_dir("new-release")
            .unwrap()
            .join(astra_platform::platform::executable("astra-rule")),
        b"corrupt",
    )
    .unwrap();
    assert!(resolve(&fixture.context, "new-release").is_err());
    fixture.store.clear_current().unwrap();
    assert!(resolve(&fixture.context, "new-release").is_err());
}

#[test]
fn resolution_never_substitutes_another_frontend_or_restarts_the_host() {
    let mut fixture = Fixture::new(false);
    fixture
        .context
        .executable
        .set_file_name(astra_platform::platform::executable("astra-server-tui"));
    let error = resolve(&fixture.context, "new-release").err().unwrap();
    assert!(error.to_string().contains("astra-server-tui"));
    fixture
        .context
        .executable
        .set_file_name(astra_platform::platform::executable("astra-host"));
    assert!(resolve(&fixture.context, "new-release").is_err());
}

#[test]
fn restart_preserves_arguments_as_values_and_marks_a_session_resume() {
    let fixture = Fixture::new(false);
    let next = resolve(&fixture.context, "new-release").unwrap().unwrap();
    let launch = windows::Launch {
        view: Some(windows::View::Connections),
        instance: Some("proxy with spaces & punctuation".into()),
        kind: Some(crate::protocol::Kind::Rule),
        window_id: Some("existing-window".into()),
    };
    let command = restart_command(&next, &launch);
    assert_eq!(command.get_program(), next.executable.as_os_str());
    let args: Vec<_> = command.get_args().collect();
    for (flag, value) in [
        ("--state-dir", next.home.as_os_str()),
        ("--config-dir", next.config.as_os_str()),
        ("--bin-dir", next.bin.as_os_str()),
        ("--lang", std::ffi::OsStr::new("zh-TW")),
        ("--view", std::ffi::OsStr::new("connections")),
        (
            "--instance",
            std::ffi::OsStr::new("proxy with spaces & punctuation"),
        ),
        ("--core", std::ffi::OsStr::new("rule")),
        ("--window-id", std::ffi::OsStr::new("existing-window")),
    ] {
        assert!(args
            .windows(2)
            .any(|pair| pair == [std::ffi::OsStr::new(flag), value]));
    }
    assert_eq!(args.last(), Some(&std::ffi::OsStr::new("--resume-ui")));
    assert!(!args.contains(&std::ffi::OsStr::new("--manager")));
    assert!(!args.contains(&std::ffi::OsStr::new("--shutdown")));
}

#[test]
fn missing_replacement_reports_a_restart_failure() {
    let mut fixture = Fixture::new(false);
    fixture.context.executable = fixture.directory.join("missing-interface");
    let error = restart(&fixture.context, &windows::Launch::default()).unwrap_err();
    assert!(error.to_string().contains("Restart the updated interface"));
}

// The current test binary is a portable child fixture. Environment values are
// set only on Command, never on this multithreaded test process.
#[test]
fn readiness_child_process() {
    let Some(path) = std::env::var_os("ASTRA_TUI_RESTART_TEST_MARKER") else {
        return;
    };
    let path = PathBuf::from(path);
    match std::env::var("ASTRA_TUI_RESTART_TEST_MODE")
        .unwrap()
        .as_str()
    {
        "ready" => signal_ready(&path).unwrap(),
        "ready-exit" => {
            signal_ready(&path).unwrap();
            std::process::exit(0);
        }
        "invalid" => fs::write(&path, b"invalid marker").unwrap(),
        "exit" => std::process::exit(17),
        "timeout" => {}
        mode => panic!("Unknown readiness fixture mode: {mode}"),
    }
    std::thread::sleep(Duration::from_secs(30));
}

fn readiness_child(path: &Path, mode: &str) -> Child {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .arg("--exact")
        .arg("self_update::tests::readiness_child_process")
        .env("ASTRA_TUI_RESTART_TEST_MARKER", path)
        .env("ASTRA_TUI_RESTART_TEST_MODE", mode)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    astra_platform::platform::background_command(&mut command, true);
    command.spawn().unwrap()
}

#[test]
fn restart_waits_for_readiness_and_removes_the_marker() {
    let fixture = Fixture::new(false);
    let path = readiness_path(&fixture.context.home).unwrap();
    assert!(!path.exists());
    assert_ne!(path, readiness_path(&fixture.context.home).unwrap());
    let mut child = readiness_child(&path, "ready");
    let result = wait_for_ready(&mut child, &path, Duration::from_secs(5));
    let running = child.try_wait().unwrap().is_none();
    let _ = child.kill();
    child.wait().unwrap();
    result.unwrap();
    assert!(running, "A ready replacement must remain running");
    assert!(!path.exists(), "Readiness marker must be consumed");
}

#[test]
fn readiness_acknowledgement_survives_a_subsequent_frontend_exit() {
    let fixture = Fixture::new(false);
    let path = readiness_path(&fixture.context.home).unwrap();
    let mut child = readiness_child(&path, "ready-exit");
    assert!(child.wait().unwrap().success());
    wait_for_ready(&mut child, &path, Duration::from_secs(5)).unwrap();
    assert!(!path.exists());
}

#[test]
fn restart_rejects_an_early_exit_and_cleans_the_marker() {
    let fixture = Fixture::new(false);
    let path = readiness_path(&fixture.context.home).unwrap();
    let mut child = readiness_child(&path, "exit");
    let error = wait_for_ready(&mut child, &path, Duration::from_secs(5)).unwrap_err();
    assert!(error.to_string().contains("exited before becoming ready"));
    assert_eq!(child.try_wait().unwrap().unwrap().code(), Some(17));
    assert!(!path.exists());
}

#[test]
fn restart_timeout_terminates_the_unready_candidate_and_cleans_the_marker() {
    let fixture = Fixture::new(false);
    let path = readiness_path(&fixture.context.home).unwrap();
    let mut child = readiness_child(&path, "timeout");
    let error = wait_for_ready(&mut child, &path, Duration::from_millis(100)).unwrap_err();
    assert!(error.to_string().contains("timed out"));
    assert!(child.try_wait().unwrap().is_some());
    assert!(!path.exists());
}

#[test]
fn restart_rejects_invalid_readiness_and_reaps_the_candidate() {
    let fixture = Fixture::new(false);
    let path = readiness_path(&fixture.context.home).unwrap();
    let mut child = readiness_child(&path, "invalid");
    let error = wait_for_ready(&mut child, &path, Duration::from_secs(5)).unwrap_err();
    assert!(error
        .to_string()
        .contains("Invalid interface readiness marker"));
    assert!(child.try_wait().unwrap().is_some());
    assert!(!path.exists());
}

#[test]
fn readiness_signal_does_not_overwrite_an_existing_file() {
    let fixture = Fixture::new(false);
    let path = readiness_path(&fixture.context.home).unwrap();
    fs::write(&path, b"existing file").unwrap();
    assert!(signal_ready(&path).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"existing file");
}

#[test]
fn maintenance_staged_verifies_release_and_rejects_corruption() {
    let fixture = Fixture::new(false);
    let mut client = crate::state::Client::new(crate::protocol::Kind::Proxy);
    client.updates.status = Some(updates::UpdateStatus {
        staged_release_id: Some("new-release".into()),
        ..Default::default()
    });
    crate::update::Command::MaintenanceStaged.run(&mut client);
    assert_eq!(
        client.updates.maintenance.staged.as_deref(),
        Some("new-release")
    );
    let mut restart = crate::update::Restart::new(true);
    assert!(restart
        .poll_client(&mut client, &fixture.context, false)
        .unwrap()
        .is_none());
    let target = restart
        .poll_client(&mut client, &fixture.context, true)
        .unwrap()
        .unwrap();
    assert_eq!(
        target.bin,
        fs::canonicalize(fixture.store.release_dir("new-release").unwrap()).unwrap()
    );
    assert!(restart
        .poll_client(&mut client, &fixture.context, true)
        .unwrap()
        .is_none());

    crate::update::Command::MaintenanceStaged.run(&mut client);
    let release = fixture.store.release_dir("new-release").unwrap();
    corrupt_payload(
        release.join(astra_platform::platform::executable("astra-rule")),
        b"corrupt",
    )
    .unwrap();
    assert!(restart
        .poll_client(&mut client, &fixture.context, true)
        .is_err());
}

fn corrupt_payload(path: PathBuf, bytes: &[u8]) -> std::io::Result<()> {
    // Published releases are read-only. Explicitly simulate owner tampering.
    let mut permissions = fs::metadata(&path)?.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(0o700);
    }
    #[cfg(not(unix))]
    permissions.set_readonly(false);
    fs::set_permissions(&path, permissions)?;
    fs::write(path, bytes)
}
