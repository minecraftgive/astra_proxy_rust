//! Shared launch parsing and manager discovery. All I/O runs on the backend executor.
use crate::{i18n, protocol, windows};
use anyhow::{Context, Result};
use astra_platform::platform::OpenOptionsExt;
use std::{
    fs::OpenOptions,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

pub const UI_REFRESH_INTERVAL: Duration = Duration::from_millis(500);
pub fn is_host_binary(executable: &Path) -> bool {
    executable
        .file_stem()
        .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("astra-manager"))
}

pub fn manager_executable(executable: &Path) -> PathBuf {
    let host = executable.with_file_name(if cfg!(windows) {
        "astra-manager.exe"
    } else {
        "astra-manager"
    });
    if host.is_file() {
        host
    } else {
        executable.to_owned()
    }
}

pub fn finish_launch(
    launch: &mut windows::Launch,
    default_kind: Option<protocol::Kind>,
    prepared: bool,
) {
    if prepared {
        return;
    }
    if let (Some(view), None) = (launch.view, &launch.window_id) {
        launch.window_id = windows::Launch::detached(view, None, protocol::Kind::Core).window_id;
    }
    // The server's default page is still a primary launch. Only an explicitly
    // requested --view creates an independent window session above.
    if launch.view.is_none() && default_kind == Some(protocol::Kind::Server) {
        launch.view = Some(windows::View::Profiles);
    }
}

pub fn headless_options(args: &[std::ffi::OsString]) -> (bool, bool) {
    let mut silent = false;
    let mut daemon = false;
    let mut args = args.iter();
    while let Some(argument) = args.next() {
        match argument.to_str() {
            Some("--silent") => silent = true,
            Some("--manager") => daemon = true,
            // Values that happen to look like flags are still values, matching
            // the real parser. In particular a directory can be "--silent".
            Some(
                "--endpoint" | "--lang" | "--state-dir" | "--config-dir" | "--bin-dir" | "--view"
                | "--instance" | "--core" | "--window-id",
            ) => {
                args.next();
            }
            _ => {}
        }
    }
    (silent, daemon)
}

pub fn validate_silent_launch(
    silent: bool,
    daemon: bool,
    shutdown: bool,
    native_console: bool,
    launch: &windows::Launch,
) -> Result<()> {
    if silent {
        anyhow::ensure!(
            cfg!(any(windows, target_os = "macos", target_os = "linux")),
            "Silent startup is supported only on Windows, macOS and Linux"
        );
        anyhow::ensure!(!daemon && !shutdown && !native_console && launch.view.is_none() && launch.window_id.is_none() && launch.instance.is_none(),
            "--silent cannot be combined with manager, shutdown, native-console or window selection options");
    }
    Ok(())
}

pub fn configure_manager_background(command: &mut Command, silent: bool) {
    astra_platform::client_os::process::configure_manager_background(command, silent);
}

pub fn local_endpoint(home: &Path) -> PathBuf {
    home.join("management.sock")
}

pub struct Options {
    pub executable: PathBuf,
    pub home: PathBuf,
    pub config_home: PathBuf,
    pub bin: PathBuf,
    pub daemon: bool,
    pub shutdown: bool,
    pub endpoint: Option<PathBuf>,
    pub launch: windows::Launch,
    pub native_console: bool,
    pub terminal_child: bool,
    pub terminal_native: bool,
    /// Run the TUI in the invoking terminal instead of a selected terminal window.
    pub here: bool,
    pub silent: bool,
    pub help: bool,
}
impl Options {
    pub fn parse(
        default_kind: Option<protocol::Kind>,
        arguments: impl IntoIterator<Item = String>,
    ) -> Result<Self> {
        let executable = std::env::current_exe()?;
        let mut home = astra_platform::platform::home_dir()?.join(".astra/tui");
        let mut config_home = astra_platform::platform::home_dir()?.join(".astra/config");
        let mut bin = executable
            .parent()
            .context("Missing executable directory")?
            .to_path_buf();
        let mut daemon = is_host_binary(&executable);
        let mut shutdown = false;
        let mut endpoint = None;
        let mut launch = windows::Launch {
            kind: default_kind,
            ..Default::default()
        };
        let mut native_console = false;
        let mut terminal_child = false;
        let mut terminal_native = false;
        let mut here = false;
        let mut args = arguments.into_iter();
        let mut help = false;
        let mut silent = false;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--endpoint" => {
                    endpoint = Some(PathBuf::from(
                        args.next()
                            .context("--endpoint requires a trusted local IPC path")?,
                    ))
                }
                "--lang" => {
                    args.next().context("--lang requires en, zh-CN or zh-TW")?;
                }
                "--state-dir" => {
                    home = PathBuf::from(args.next().context("--state-dir requires a path")?)
                }
                "--config-dir" => {
                    config_home =
                        PathBuf::from(args.next().context("--config-dir requires a path")?)
                }
                "--bin-dir" => {
                    bin = PathBuf::from(args.next().context("--bin-dir requires a path")?);
                }
                "--view" => {
                    launch.view = Some(windows::View::parse(
                        &args.next().context("--view requires a page")?,
                    )?)
                }
                "--instance" => {
                    launch.instance = Some(args.next().context("--instance requires a name")?)
                }
                "--core" => {
                    launch.kind = Some(
                        match args
                            .next()
                            .context("--core requires core or server")?
                            .as_str()
                        {
                            "core" => protocol::Kind::Core,
                            "server" => protocol::Kind::Server,
                            _ => anyhow::bail!("--core requires core or server"),
                        },
                    )
                }
                "--window-id" => {
                    launch.window_id = Some(args.next().context("--window-id requires an ID")?)
                }
                "--native-console" => native_console = true,
                "--terminal-child" => terminal_child = true,
                "--terminal-native" => terminal_native = true,
                "--here" => here = true,
                "--silent" => silent = true,
                "--manager" => daemon = true,
                "--shutdown" => shutdown = true,
                "--help" | "-h" => {
                    help = true;
                    break;
                }
                _ => anyhow::bail!("Unknown argument: {arg}"),
            }
        }
        anyhow::ensure!(
            !(terminal_child && terminal_native)
                && (!(terminal_child || terminal_native) || (!silent && !daemon && !shutdown)),
            "Terminal host flags require an interactive frontend and cannot be combined"
        );
        anyhow::ensure!(
            !here || (!silent && !daemon && !shutdown),
            "--here requires an interactive frontend"
        );
        anyhow::ensure!(
            !here || cfg!(not(windows)),
            "--here is not supported on Windows; use --native-console"
        );
        validate_silent_launch(silent, daemon, shutdown, native_console, &launch)?;
        // Terminal handoffs already carry the parsed view and window identity.
        // In particular the server's default Profiles view remains a primary
        // window so it still runs configured instance startup exactly once.
        finish_launch(&mut launch, default_kind, terminal_child || terminal_native);
        #[cfg(not(windows))]
        let _ = native_console;
        Ok(Self {
            executable,
            home,
            config_home,
            bin,
            daemon,
            shutdown,
            endpoint,
            launch,
            native_console,
            terminal_child,
            terminal_native,
            here,
            silent,
            help,
        })
    }
}

pub async fn ensure_manager(
    socket: &Path,
    manager_binary: &Path,
    context: &windows::Context,
    silent: bool,
) -> Result<()> {
    if protocol::instances(socket).await.is_err() {
        anyhow::ensure!(
            manager_binary != context.executable,
            "The separate astra-manager executable is required; install a complete package"
        );
        if socket.exists() {
            astra_platform::platform::recover_stale_manager_endpoint(socket)
                .with_context(|| format!("Manager endpoint is unavailable and could not be safely recovered: {}. Inspect {} and running cores", socket.display(), context.home.join("manager.log").display()))?;
        }
        anyhow::ensure!(!socket.exists(), "Manager socket is present but unavailable. Inspect manager.log and running cores before removing a stale socket.");
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(context.home.join("manager.log"))?;
        let mut command = Command::new(manager_binary);
        command
            .arg("--manager")
            .arg("--state-dir")
            .arg(&context.home)
            .arg("--config-dir")
            .arg(&context.config)
            .arg("--bin-dir")
            .arg(&context.bin);
        command
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        configure_manager_background(&mut command, silent);
        let mut child = command.spawn()?;
        let mut ready = false;
        // Poll quickly at first: the manager normally binds within a few ms.
        for attempt in 0..120 {
            if protocol::instances(socket).await.is_ok() {
                ready = true;
                break;
            }
            if let Some(status) = child.try_wait()? {
                anyhow::bail!(
                    "Manager exited ({status}); see {}",
                    context.home.join("manager.log").display()
                );
            }
            tokio::time::sleep(Duration::from_millis(if attempt < 20 { 10 } else { 50 })).await;
        }
        anyhow::ensure!(ready, "Manager did not become ready; inspect manager.log");
    }
    let storage = protocol::storage_paths(socket).await
        .context("The running manager does not support separate configuration storage. Exit it and restart astra-tui")?;
    anyhow::ensure!(storage.config == context.config && storage.state == context.home,
        "The manager for this state directory is using configuration directory {}. Use that --config-dir or a separate --state-dir", storage.config.display());
    Ok(())
}

pub struct Prepared {
    pub socket: PathBuf,
    pub context: windows::Context,
    pub launch: windows::Launch,
    pub silent: bool,
}

/// Resolve storage and connect or launch the independent manager. Call from a
/// Tokio backend thread, never from a native UI event callback.
pub async fn prepare(options: &Options) -> Result<Prepared> {
    astra_platform::storage::private_dir(&options.home)?;
    let home = std::fs::canonicalize(&options.home)?;
    let mut context = windows::Context {
        executable: options.executable.clone(),
        home,
        config: std::path::absolute(&options.config_home)?,
        bin: std::path::absolute(&options.bin)?,
        language: i18n::language(),
    };
    let socket = if let Some(endpoint) = &options.endpoint {
        anyhow::ensure!(!options.daemon, "--endpoint cannot start a manager");
        let endpoint = std::fs::canonicalize(endpoint)
            .context("Manager endpoint does not exist; start its independent service first")?;
        protocol::configure(endpoint.clone());
        let hello = protocol::request(
            &endpoint,
            astra_ipc::management::v2::RequestBody::Query(astra_ipc::management::v2::Query::Hello),
        )
        .await?;
        if let astra_ipc::management::v2::ResponseBody::Hello(hello) = hello {
            anyhow::ensure!(hello.role == "agent", "Unsupported manager endpoint role");
            protocol::check_hello(&hello)?;
        }
        endpoint
    } else {
        astra_platform::storage::private_dir(&context.config)?;
        context.config = std::fs::canonicalize(&context.config)?;
        anyhow::ensure!(
            context.config != context.home
                && !context.config.starts_with(&context.home)
                && !context.home.starts_with(&context.config),
            "Configuration and state directories must be separate, non-nested directories"
        );
        let manager = manager_executable(&options.executable);
        context.bin = std::fs::canonicalize(&context.bin)?;
        let socket = local_endpoint(&context.home);
        astra_platform::platform::validate_state_directory(&context.home)?;
        if !options.shutdown {
            ensure_manager(&socket, &manager, &context, options.silent).await?;
        }
        socket
    };
    Ok(Prepared {
        socket,
        context,
        launch: options.launch.clone(),
        silent: options.silent,
    })
}

#[cfg(test)]
#[path = "test/bootstrap_test.rs"]
mod tests;
