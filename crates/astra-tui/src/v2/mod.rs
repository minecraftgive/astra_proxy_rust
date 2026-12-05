//! Clean-sheet Astra TUI v2 runtime, RAII terminal guard, event loop, and TestBackend entry point.
pub mod action;
pub mod backend;
pub mod i18n;
pub mod modals;
pub mod shell;
pub mod state;
pub mod theme;
pub mod ws_control;
pub mod ws_logs;
pub mod ws_profiles;
pub mod ws_routing;
pub mod ws_traffic;
#[cfg(test)]
mod tests;

use crate::client::external_editor::{self, Draft};
use crate::v2::action::{DocKind, ElevationOffer, KeyOutcome, UiCommand};
use crate::v2::state::AppState;
use anyhow::Result;
use crossterm::{
    event::{
        DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
    },
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use futures_util::StreamExt;
use ratatui::{backend::CrosstermBackend, Frame, Terminal};
use std::{
    io::{self, Stdout},
    path::PathBuf,
    time::Duration,
};
use tokio::sync::mpsc;

const UI_TICK_INTERVAL: Duration = Duration::from_millis(250);

struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
    active: bool,
    mouse: bool,
}

impl TerminalGuard {
    fn enter(mouse: bool) -> Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen, EnableBracketedPaste)?;
        if mouse {
            execute!(stdout, EnableMouseCapture)?;
        }
        let backend = CrosstermBackend::new(stdout);
        let mut terminal = Terminal::new(backend)?;
        terminal.hide_cursor()?;
        terminal.clear()?;
        Ok(Self {
            terminal,
            active: true,
            mouse,
        })
    }

    fn suspend(&mut self) -> Result<()> {
        if !self.active {
            return Ok(());
        }
        self.active = false;
        let _ = self.terminal.show_cursor();
        let mut stdout = io::stdout();
        if self.mouse {
            let _ = execute!(stdout, DisableMouseCapture);
        }
        let _ = execute!(stdout, DisableBracketedPaste, LeaveAlternateScreen);
        disable_raw_mode()?;
        Ok(())
    }

    fn resume(&mut self) -> Result<()> {
        if self.active {
            return Ok(());
        }
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen, EnableBracketedPaste)?;
        if self.mouse {
            execute!(stdout, EnableMouseCapture)?;
        }
        self.terminal.hide_cursor()?;
        self.terminal.clear()?;
        self.active = true;
        Ok(())
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = self.suspend();
        }
    }
}

fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(
            io::stdout(),
            DisableMouseCapture,
            DisableBracketedPaste,
            LeaveAlternateScreen,
            crossterm::cursor::Show
        );
        default_hook(info);
    }));
}

/// Render the entire TUI application into `frame` (used by both live runtime and `TestBackend` tests).
pub fn render_app(app: &AppState, frame: &mut Frame<'_>) {
    shell::render(app, frame);
}

pub async fn run(
    endpoint: PathBuf,
    context: crate::windows::Context,
    launch: crate::windows::Launch,
) -> Result<()> {
    install_panic_hook();

    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (event_tx, mut event_rx) = mpsc::unbounded_channel();

    let mut app = AppState::new(endpoint.clone(), context.clone(), launch.clone(), cmd_tx);
    let _backend_task = backend::spawn(
        endpoint,
        context.clone(),
        launch.instance.clone(),
        cmd_rx,
        event_tx,
    );

    // Trigger initial workspace loads if starting directly on a data workspace.
    let initial_tab = app.tab;
    app.switch_tab(initial_tab);

    let mut guard = TerminalGuard::enter(app.mouse_enabled)?;
    let mut events = Some(EventStream::new());
    let mut ui_tick = tokio::time::interval(UI_TICK_INTERVAL);
    ui_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    guard.terminal.draw(|frame| render_app(&app, frame))?;

    loop {
        if app.should_quit {
            break;
        }

        let mut dirty = false;
        let mut pending_editor: Option<(PathBuf, String, DocKind)> = None;

        tokio::select! {
            maybe_ev = async {
                match events.as_mut() {
                    Some(stream) => stream.next().await,
                    None => std::future::pending().await,
                }
            } => {
                match maybe_ev {
                    Some(Ok(ev)) => {
                        dirty = true;
                        let sz = guard.terminal.size()?;
                        let area = ratatui::layout::Rect::new(0, 0, sz.width, sz.height);
                        pending_editor = handle_terminal_event(&mut app, ev, area);
                    }
                    Some(Err(err)) => {
                        return Err(err.into());
                    }
                    None => break,
                }
            }
            maybe_be = event_rx.recv() => {
                if let Some(ev) = maybe_be {
                    dirty = true;
                    app.apply_backend_event(ev);
                    // Drain queued backend updates before rendering to avoid frame lag.
                    while let Ok(more) = event_rx.try_recv() {
                        app.apply_backend_event(more);
                    }
                }
            }
            _ = ui_tick.tick() => {
                app.tick = app.tick.wrapping_add(1);
                let had_toast = app.toast.is_some();
                app.clear_expired_toast();
                if app.busy_label.is_some() || had_toast != app.toast.is_some() {
                    dirty = true;
                }
            }
        }

        if let Some((path, instance, kind)) = pending_editor {
            events.take();
            handle_external_editor(&mut guard, &mut app, path, instance, kind).await;
            events = Some(EventStream::new());
            dirty = true;
        }

        if let Some(offer) = app.pending_elevation_handoff.take() {
            events.take();
            handle_unix_elevation(&mut guard, &mut app, offer).await;
            events = Some(EventStream::new());
            dirty = true;
        }

        if app.should_quit {
            break;
        }

        if dirty {
            guard.terminal.draw(|frame| render_app(&app, frame))?;
        }
    }

    Ok(())
}

fn handle_terminal_event(
    app: &mut AppState,
    ev: Event,
    area: ratatui::layout::Rect,
) -> Option<(PathBuf, String, DocKind)> {
    match ev {
        Event::Key(key) if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) => {
            match shell::handle_key(app, key) {
                KeyOutcome::Quit => {
                    app.should_quit = true;
                    None
                }
                KeyOutcome::OpenExternalEditor {
                    path,
                    instance,
                    kind,
                } => Some((path, instance, kind)),
                KeyOutcome::Handled | KeyOutcome::Ignored => None,
            }
        }
        Event::Mouse(mouse) => {
            shell::handle_mouse(app, mouse, area);
            None
        }
        Event::Paste(text) => {
            for ch in text.chars() {
                let code = match ch {
                    '\n' | '\r' => {
                        if matches!(app.modal, Some(modals::ModalState::TextEditor(_))) {
                            KeyCode::Enter
                        } else {
                            continue;
                        }
                    }
                    c if !c.is_control() => KeyCode::Char(c),
                    _ => continue,
                };
                let outcome = shell::handle_key(app, KeyEvent::new(code, KeyModifiers::NONE));
                if let KeyOutcome::OpenExternalEditor {
                    path,
                    instance,
                    kind,
                } = outcome
                {
                    return Some((path, instance, kind));
                }
            }
            None
        }
        Event::Resize(_, _) => None,
        _ => None,
    }
}

async fn handle_external_editor(
    guard: &mut TerminalGuard,
    app: &mut AppState,
    path: PathBuf,
    instance: String,
    kind: DocKind,
) {
    let scope = match &kind {
        DocKind::Core => crate::app::EditorScope::Config,
        DocKind::Routing => crate::app::EditorScope::Routing,
        DocKind::Nodes(_) => crate::app::EditorScope::Nodes,
    };

    let doc_match = match &kind {
        DocKind::Routing => app
            .routing_doc
            .as_ref()
            .filter(|d| d.instance == instance)
            .map(|d| (d.original.clone(), d.text.clone())),
        DocKind::Core | DocKind::Nodes(_) => app
            .loaded_doc
            .as_ref()
            .filter(|d| d.instance == instance && d.kind == kind)
            .map(|d| (d.original.clone(), d.text.clone())),
    };

    let (original, current_text) = match doc_match {
        Some(pair) => pair,
        None => match tokio::fs::read_to_string(&path).await {
            Ok(txt) => (txt.clone(), txt),
            Err(err) => {
                app.set_toast(false, format!("Cannot read file for editor: {err}"));
                return;
            }
        },
    };

    let draft = match Draft::create_scoped(&app.context.home, instance.clone(), scope, current_text)
    {
        Ok(d) => d,
        Err(err) => {
            app.set_toast(false, format!("{err:#}"));
            return;
        }
    };

    let cmd = match external_editor::command() {
        Ok(c) => c,
        Err(err) => {
            let _ = std::fs::remove_file(&draft.path);
            app.set_toast(false, format!("{err:#}"));
            return;
        }
    };

    if let Err(err) = guard.suspend() {
        let _ = std::fs::remove_file(&draft.path);
        app.set_toast(false, format!("Suspend terminal failed: {err:#}"));
        return;
    }

    let draft_for_launch = draft.clone();
    let working_dir = std::env::current_dir().unwrap_or_else(|_| app.context.config.clone());
    let launch_res = tokio::task::spawn_blocking(move || {
        external_editor::launch(&cmd, &draft_for_launch, &working_dir)
    })
    .await;

    let _ = guard.resume();

    let edited = match launch_res {
        Ok(Ok(())) => draft.read(),
        Ok(Err(err)) => Err(err),
        Err(err) => Err(err.into()),
    };
    let _ = std::fs::remove_file(&draft.path);

    match edited {
        Ok(new_text) => {
            if new_text == original {
                app.set_toast(
                    true,
                    crate::v2::i18n::tr(app.lang, "未修改配置", "No changes made"),
                );
            } else {
                match kind {
                    DocKind::Core => app.send(UiCommand::SaveConfig {
                        instance,
                        original,
                        text: new_text,
                    }),
                    DocKind::Routing => app.send(UiCommand::SaveRouting {
                        instance,
                        original,
                        text: new_text,
                    }),
                    DocKind::Nodes(node_path) => app.send(UiCommand::SaveNodes {
                        instance,
                        path: node_path,
                        original: Some(original),
                        text: new_text,
                    }),
                }
            }
        }
        Err(err) => {
            app.set_toast(false, format!("{err:#}"));
        }
    }
}

async fn handle_unix_elevation(
    guard: &mut TerminalGuard,
    app: &mut AppState,
    offer: ElevationOffer,
) {
    if let Err(err) = guard.suspend() {
        app.set_toast(false, format!("Suspend terminal failed: {err:#}"));
        app.send(UiCommand::CancelElevation {
            instance: offer.instance,
            ticket: offer.ticket,
        });
        return;
    }

    let sudo = offer.sudo.clone();
    let binary = offer.binary.clone();
    let socket = offer.socket.clone();
    let ticket = offer.ticket.clone();
    let status = tokio::task::spawn_blocking(move || {
        std::process::Command::new(sudo)
            .arg(binary)
            .arg("--unix-elevated")
            .arg(socket)
            .arg(ticket)
            .status()
    })
    .await;

    let _ = guard.resume();

    match status {
        Ok(Ok(exit)) if exit.success() => {
            app.send(UiCommand::WaitElevation {
                instance: offer.instance,
                ticket: offer.ticket,
            });
        }
        Ok(Ok(exit)) => {
            app.send(UiCommand::CancelElevation {
                instance: offer.instance,
                ticket: offer.ticket,
            });
            app.set_toast(false, format!("sudo exited with {exit}"));
        }
        Ok(Err(err)) => {
            app.send(UiCommand::CancelElevation {
                instance: offer.instance,
                ticket: offer.ticket,
            });
            app.set_toast(false, format!("Failed to invoke sudo: {err}"));
        }
        Err(err) => {
            app.send(UiCommand::CancelElevation {
                instance: offer.instance,
                ticket: offer.ticket,
            });
            app.set_toast(false, format!("Elevation task failed: {err}"));
        }
    }
}
