#[cfg(all(unix, test))]
use crate::client::bootstrap::configure_manager_background;
#[cfg(test)]
use crate::client::bootstrap::{finish_launch, validate_silent_launch};
use crate::client::bootstrap::{headless_options, manager_executable};
use crate::{i18n, protocol, ui, windows};
use anyhow::{Context, Result};
#[cfg(all(unix, test))]
use std::process::{Command, Stdio};
use std::{path::PathBuf, time::Duration};

// Shared cadence for passive UI data, core subscriptions and log tailing.
pub(crate) const UI_REFRESH_INTERVAL: Duration = Duration::from_millis(500);

pub(crate) fn is_manager_invocation(args: &[std::ffi::OsString]) -> bool {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.to_str() {
            Some(
                "--network-diagnostics-stream"
                | "--manager"
                | "--config"
                | "--status"
                | "--agent-id",
            ) => return true,
            Some(
                "--endpoint" | "--lang" | "--state-dir" | "--config-dir" | "--bin-dir"
                | "--view" | "--instance" | "--core" | "--core-socket",
            ) => {
                iter.next();
            }
            _ => {}
        }
    }
    false
}

pub(crate) async fn run() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if is_manager_invocation(&args) {
        return astra_manager::run().await;
    }
    // Decide before localization/argument validation can fail. Silent launches
    // must never allocate a console and must log early failures as well.
    let (mut silent, _daemon) = headless_options(&args);
    #[cfg(windows)]
    let console = if !silent {
        // CLI help/errors can use the invoking shell, preserving redirected
        // output. An interactive UI gets its own console after validation.
        windows::prepare_console(windows::ConsoleMode::CommandLine)
    } else {
        Ok(())
    };
    #[cfg(not(windows))]
    let console: Result<()> = Ok(());
    let result = match console {
        Ok(()) => run_inner(&mut silent).await,
        Err(error) => Err(error),
    };
    if silent {
        if let Err(error) = &result {
            let home = args
                .windows(2)
                .rev()
                .find(|pair| pair[0] == "--state-dir")
                .map(|pair| PathBuf::from(&pair[1]))
                .or_else(|| {
                    astra_platform::platform::home_dir()
                        .ok()
                        .map(|p| p.join(".astra/tui"))
                });
            if let Some(home) = home {
                let _ = ui::log_startup(&home, &format!("Startup failed: {error:#}"));
            }
        }
    }
    #[cfg(windows)]
    if !silent {
        if let Err(error) = &result {
            // A double-clicked GUI frontend may fail before it opens the TUI.
            // Keep such errors visible without changing redirected CLI errors.
            windows::report_startup_error(&format!("{error:#}"));
        }
    }
    result
}

#[cfg(windows)]
fn prepare_interactive_console(
    native_console: bool,
    terminal_child: bool,
    launch: &windows::Launch,
) -> Result<()> {
    windows::prepare_console(if terminal_child {
        windows::ConsoleMode::Hosted
    } else if native_console {
        windows::ConsoleMode::NewWindow
    } else {
        windows::ConsoleMode::Interactive
    })?;
    crossterm::execute!(
        std::io::stdout(),
        crossterm::terminal::SetTitle(format!(
            "Astra · {}",
            launch.view.unwrap_or(windows::View::Dashboard).name()
        ))
    )?;
    Ok(())
}

fn should_launch_terminal(
    hosted: bool,
    native: bool,
    here: bool,
    preference: &str,
    tty: bool,
) -> bool {
    !hosted && !native && !here && (cfg!(windows) || preference != "auto" || !tty)
}

/// A remote shell cannot see windows opened on the host's desktop, so an
/// interactive SSH session always keeps the TUI in its own terminal.
fn remote_session(tty: bool) -> bool {
    !cfg!(windows)
        && tty
        && ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]
            .iter()
            .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

fn terminal_arguments(
    context: &windows::Context,
    launch: &windows::Launch,
    explicit_language: bool,
) -> Result<Vec<std::ffi::OsString>> {
    let mut context = context.clone();
    // Terminal profiles can change the working directory of the new process.
    context.config = std::path::absolute(&context.config)?;
    context.bin = std::path::absolute(&context.bin)?;
    let mut args = context.arguments(launch);
    if !explicit_language {
        // The main window has not applied its saved language yet. Let the
        // hosted UI load it, instead of turning the system locale into a CLI
        // override. New windows already know the active UI language.
        if let Some(index) = args.iter().position(|arg| arg == "--lang") {
            args.drain(index..index + 2);
        }
    }
    Ok(args)
}

async fn launch_terminal(
    context: &windows::Context,
    launch: &windows::Launch,
    terminal_child: bool,
    terminal_native: bool,
    here: bool,
) -> Result<bool> {
    use std::io::IsTerminal;
    if terminal_child || terminal_native {
        return Ok(false);
    }
    let tty = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    anyhow::ensure!(!here || tty, "--here requires an interactive terminal");
    let here = here || remote_session(tty);
    let args = terminal_arguments(context, launch, i18n::command_line_language())?;
    let context = context.clone();
    tokio::task::spawn_blocking(move || {
        let preference = ui::preferred_terminal(&context.home);
        if !should_launch_terminal(terminal_child, terminal_native, here, &preference, tty) {
            return Ok(false);
        }
        match crate::terminals::launch(&preference, &context.executable, &args)? {
            crate::terminals::LaunchOutcome::Native => Ok(false),
            crate::terminals::LaunchOutcome::Launched { .. } => Ok(true),
        }
    })
    .await
    .context("Choose terminal")?
}

async fn run_inner(silent: &mut bool) -> Result<()> {
    i18n::init()?;
    let options = crate::client::bootstrap::Options::parse(std::env::args().skip(1))?;
    *silent = options.silent;
    let crate::client::bootstrap::Options {
        executable,
        mut home,
        mut config_home,
        mut bin,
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
    } = options;
    #[cfg(not(windows))]
    let _ = native_console;
    if help {
        let program = "astra-tui";
        println!(
            "{program} [--lang en|zh-CN|zh-TW] [--state-dir DIR] [--config-dir DIR] [--bin-dir DIR]\n{}",
            i18n::t("--manager: run manager · --shutdown: stop all\nq: close UI; instances keep running")
        );
        #[cfg(not(windows))]
        println!("--here: run the TUI in the current terminal instead of opening a terminal window (automatic over SSH)");
        println!("--endpoint PATH: connect to a trusted local manager IPC endpoint");
        println!("--core-socket PATH: connect directly to a standalone core control socket (Direct Core mode)");
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        println!("--silent: start the manager and configured auto-start instances without opening the TUI; errors are saved to STATE_DIR/startup.log");
        println!("--view overview|proxies|connections|dns|rules|profiles|logs|monitor|diagnostics|settings|tui-log [--instance NAME]");

        return Ok(());
    }
    astra_platform::storage::private_dir(&home)?;
    home = std::fs::canonicalize(home)?;
    if let Some(core_socket) = launch.core_socket.clone() {
        anyhow::ensure!(!daemon, "--core-socket cannot start a manager");
        anyhow::ensure!(!shutdown, "--core-socket cannot shut down a manager");
        let core_socket = std::path::absolute(core_socket)?;
        let context = windows::Context {
            executable,
            home,
            config: std::path::absolute(config_home)?,
            bin: std::path::absolute(bin)?,
            language: i18n::language(),
        };
        if launch_terminal(&context, &launch, terminal_child, terminal_native, here).await? {
            return Ok(());
        }
        #[cfg(windows)]
        prepare_interactive_console(native_console, terminal_child, &launch)?;
        return ui::run(core_socket, context, launch).await;
    }
    if let Some(endpoint) = endpoint {
        anyhow::ensure!(!daemon, "--endpoint cannot start a manager");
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
            crate::client::protocol::check_hello(&hello)?;
        }
        if shutdown {
            println!(
                "{}",
                protocol::run_cli(&endpoint, protocol::Action::Shutdown).await?
            );
            return Ok(());
        }
        let context = windows::Context {
            executable,
            home,
            config: std::path::absolute(config_home)?,
            bin: std::path::absolute(bin)?,
            language: i18n::language(),
        };
        return if silent {
            ui::run_silent(endpoint, context).await
        } else {
            if launch_terminal(&context, &launch, terminal_child, terminal_native, here).await? {
                return Ok(());
            }
            #[cfg(windows)]
            prepare_interactive_console(native_console, terminal_child, &launch)?;
            ui::run(endpoint, context, launch).await
        };
    }
    astra_platform::storage::private_dir(&config_home)?;
    config_home = std::fs::canonicalize(config_home)?;
    anyhow::ensure!(
        config_home != home && !config_home.starts_with(&home) && !home.starts_with(&config_home),
        "Configuration and state directories must be separate, non-nested directories"
    );
    let manager_binary = manager_executable(&executable);
    bin = std::fs::canonicalize(bin)?;
    let socket = crate::client::bootstrap::local_endpoint(&home);
    astra_platform::platform::validate_state_directory(&home)?;
    anyhow::ensure!(!daemon, "--manager must dispatch before frontend startup");
    if shutdown {
        let message = protocol::run_cli(&socket, protocol::Action::Shutdown).await?;
        println!("{}", i18n::t(&message));
        return Ok(());
    }
    crate::client::bootstrap::ensure_manager(
        &socket,
        &manager_binary,
        &windows::Context {
            executable: executable.clone(),
            home: home.clone(),
            config: config_home.clone(),
            bin: bin.clone(),
            language: i18n::language(),
        },
        silent,
    )
    .await?;
    let context = windows::Context {
        executable,
        home,
        config: config_home,
        bin,
        language: i18n::language(),
    };
    if silent {
        ui::run_silent(socket, context).await
    } else {
        if launch_terminal(&context, &launch, terminal_child, terminal_native, here).await? {
            return Ok(());
        }
        #[cfg(windows)]
        prepare_interactive_console(native_console, terminal_child, &launch)?;
        ui::run(socket, context, launch).await
    }
}

#[cfg(test)]
#[path = "test/entry_test.rs"]
mod tests;

#[cfg(test)]
#[test]
fn entry_dispatches_manager_flags() {
    let os = |items: &[&str]| items.iter().map(std::ffi::OsString::from).collect::<Vec<_>>();
    assert!(crate::entry::is_manager_invocation(&os(&[
        "--network-diagnostics-stream"
    ])));
    for flag in ["--manager", "--config", "--status", "--agent-id"] {
        assert!(crate::entry::is_manager_invocation(&os(&[flag])), "{flag}");
        // Value-taking frontend flags must not misclassify their values as manager flags.
        assert!(
            !crate::entry::is_manager_invocation(&os(&["--instance", flag])),
            "value after --instance: {flag}"
        );
    }
    assert!(!crate::entry::is_manager_invocation(&os(&[
        "--view", "profiles"
    ])));
}
