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
pub mod ws_settings;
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
        Event, EventStream, KeyEventKind,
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

fn rollback_terminal(raw: bool, alt: bool, paste: bool, mouse_enabled: bool) {
    let mut stdout = io::stdout();
    let _ = execute!(stdout, crossterm::cursor::Show);
    if mouse_enabled {
        let _ = execute!(stdout, DisableMouseCapture);
    }
    if paste {
        let _ = execute!(stdout, DisableBracketedPaste);
    }
    if alt {
        let _ = execute!(stdout, LeaveAlternateScreen);
    }
    if raw {
        let _ = disable_raw_mode();
    }
}

fn configure_terminal(mouse: bool) -> Result<()> {
    enable_raw_mode()?;
    let mut alt = false;
    let mut paste = false;
    let mut mouse_enabled = false;
    let res: Result<()> = (|| {
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen)?;
        alt = true;
        execute!(stdout, EnableBracketedPaste)?;
        paste = true;
        if mouse {
            execute!(stdout, EnableMouseCapture)?;
            mouse_enabled = true;
        }
        Ok(())
    })();
    if let Err(err) = res {
        rollback_terminal(true, alt, paste, mouse_enabled);
        return Err(err);
    }
    Ok(())
}

impl TerminalGuard {
    fn enter(mouse: bool) -> Result<Self> {
        configure_terminal(mouse)?;
        let backend = CrosstermBackend::new(io::stdout());
        let mut terminal = match Terminal::new(backend) {
            Ok(t) => t,
            Err(err) => {
                rollback_terminal(true, true, true, mouse);
                return Err(err.into());
            }
        };
        if let Err(err) = terminal.hide_cursor().and_then(|_| terminal.clear()) {
            rollback_terminal(true, true, true, mouse);
            return Err(err.into());
        }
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
        let _ = self.terminal.show_cursor();
        let mut stdout = io::stdout();
        if self.mouse {
            let _ = execute!(stdout, DisableMouseCapture);
        }
        let _ = execute!(stdout, DisableBracketedPaste, LeaveAlternateScreen);
        disable_raw_mode()?;
        self.active = false;
        Ok(())
    }

    fn resume(&mut self) -> Result<()> {
        if self.active {
            return Ok(());
        }
        configure_terminal(self.mouse)?;
        if let Err(err) = self.terminal.hide_cursor().and_then(|_| self.terminal.clear()) {
            rollback_terminal(true, true, true, self.mouse);
            return Err(err.into());
        }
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

struct PendingExternalEditor {
    path: PathBuf,
    instance: String,
    kind: DocKind,
    draft_text: Option<String>,
    original: Option<String>,
}

pub async fn run(
    endpoint: PathBuf,
    mut context: crate::windows::Context,
    launch: crate::windows::Launch,
) -> Result<()> {
    install_panic_hook();

    let (prefs_path, prefs, prefs_err) = tokio::task::spawn_blocking({
        let home = context.home.clone();
        move || {
            let path = crate::client::protocol::session_home(&home)
                .unwrap_or(home)
                .join(crate::client::preferences::FILE);
            let (prefs, err) = crate::client::preferences::load(&path);
            (path, prefs, err)
        }
    })
    .await
    .unwrap_or_else(|_| {
        (
            context.home.join(crate::client::preferences::FILE),
            Default::default(),
            None,
        )
    });
    if !crate::i18n::command_line_language() {
        if let Some(saved_lang) = prefs.language.language() {
            crate::i18n::set_language(Some(saved_lang));
            context.language = saved_lang;
        }
    }

    let (cmd_tx, cmd_rx) = mpsc::channel(crate::v2::state::CMD_CHANNEL_CAP);
    let (event_tx, mut event_rx) = mpsc::channel(crate::v2::state::EVENT_CHANNEL_CAP);

    let mut app = AppState::new(endpoint.clone(), context.clone(), launch.clone(), cmd_tx);
    app.apply_backend_event(crate::v2::action::BackendEvent::PreferencesLoaded {
        path: prefs_path,
        preferences: prefs,
        error: prefs_err,
    });
    let backend_task = backend::spawn(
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
    let shutdown = astra_platform::platform::shutdown_signal();
    tokio::pin!(shutdown);

    guard.terminal.draw(|frame| render_app(&app, frame))?;

    let loop_result: Result<()> = loop {
        if app.should_quit {
            break Ok(());
        }

        let mut dirty = false;
        let mut pending_editor: Option<PendingExternalEditor> = None;

        tokio::select! {
            _ = &mut shutdown => {
                app.should_quit = true;
                break Ok(());
            }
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
                        break Err(err.into());
                    }
                    None => break Ok(()),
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

        if let Some(editor_req) = pending_editor {
            events.take();
            if let Err(err) = handle_external_editor(&mut guard, &mut app, editor_req).await {
                break Err(err);
            }
            events = Some(EventStream::new());
            dirty = true;
        }

        if let Some(offer) = app.pending_elevation_handoff.take() {
            events.take();
            if let Err(err) = handle_unix_elevation(&mut guard, &mut app, offer).await {
                break Err(err);
            }
            events = Some(EventStream::new());
            dirty = true;
        }

        if app.should_quit {
            break Ok(());
        }

        if dirty {
            guard.terminal.draw(|frame| render_app(&app, frame))?;
        }
    };

    let had_elevation = matches!(app.modal, Some(modals::ModalState::UnixElevation(_)))
        || app.pending_elevation_handoff.is_some()
        || app.queued_modals.iter().any(|q| {
            matches!(q, crate::v2::state::QueuedModal::ElevationOffer(_))
        });
    app.cancel_pending_elevation();
    if had_elevation {
        // Give the backend actor a brief moment to accept CancelElevation before closing cmd_tx.
        tokio::task::yield_now().await;
    }
    drop(app);
    let _ = tokio::time::timeout(Duration::from_millis(200), backend_task).await;
    let suspend_res = guard.suspend();
    loop_result?;
    suspend_res
}

fn handle_terminal_event(
    app: &mut AppState,
    ev: Event,
    area: ratatui::layout::Rect,
) -> Option<PendingExternalEditor> {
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
                    draft_text,
                    original,
                } => Some(PendingExternalEditor {
                    path,
                    instance,
                    kind,
                    draft_text,
                    original,
                }),
                KeyOutcome::Handled | KeyOutcome::Ignored => None,
            }
        }
        Event::Mouse(mouse) => {
            shell::handle_mouse(app, mouse, area);
            None
        }
        Event::Paste(text) => {
            shell::handle_paste(app, &text);
            None
        }
        Event::Resize(_, _) => None,
        _ => None,
    }
}

async fn handle_external_editor(
    guard: &mut TerminalGuard,
    app: &mut AppState,
    req: PendingExternalEditor,
) -> Result<()> {
    let PendingExternalEditor {
        path,
        instance,
        kind,
        draft_text,
        original,
    } = req;

    let scope = match &kind {
        DocKind::Core => crate::app::EditorScope::Config,
        DocKind::Routing => crate::app::EditorScope::Routing,
        DocKind::Nodes(_) => crate::app::EditorScope::Nodes,
    };

    let (original, current_text) = if let Some(text) = draft_text {
        let orig = original.unwrap_or_else(|| text.clone());
        (orig, text)
    } else {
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
        match doc_match {
            Some(pair) => pair,
            None => match tokio::fs::read_to_string(&path).await {
                Ok(txt) => (txt.clone(), txt),
                Err(err) => {
                    app.set_toast(false, format!("Cannot read file for editor: {err}"));
                    return Ok(());
                }
            },
        }
    };

    let home = app.context.home.clone();
    let inst_for_draft = instance.clone();
    let text_for_draft = current_text.clone();
    let draft = match tokio::task::spawn_blocking(move || {
        Draft::create_scoped(&home, inst_for_draft, scope, text_for_draft)
    })
    .await
    {
        Ok(Ok(d)) => d,
        Ok(Err(err)) => {
            app.set_toast(false, format!("{err:#}"));
            return Ok(());
        }
        Err(err) => {
            app.set_toast(false, format!("Draft task failed: {err}"));
            return Ok(());
        }
    };

    let cmd = match external_editor::command() {
        Ok(c) => c,
        Err(err) => {
            let p = draft.path.clone();
            let _ = tokio::task::spawn_blocking(move || std::fs::remove_file(&p)).await;
            app.set_toast(false, format!("{err:#}"));
            return Ok(());
        }
    };

    if let Err(err) = guard.suspend() {
        let p = draft.path.clone();
        let _ = tokio::task::spawn_blocking(move || std::fs::remove_file(&p)).await;
        app.set_toast(false, format!("Suspend terminal failed: {err:#}"));
        return Ok(());
    }

    let draft_for_launch = draft.clone();
    let working_dir = std::env::current_dir().unwrap_or_else(|_| app.context.config.clone());
    let launch_res = tokio::task::spawn_blocking(move || {
        external_editor::launch(&cmd, &draft_for_launch, &working_dir)
    })
    .await;

    guard.resume()?;

    let edited = match launch_res {
        Ok(Ok(())) => {
            let draft_for_read = draft.clone();
            match tokio::task::spawn_blocking(move || draft_for_read.read()).await {
                Ok(res) => res,
                Err(err) => Err(err.into()),
            }
        }
        Ok(Err(err)) => Err(err),
        Err(err) => Err(err.into()),
    };

    match edited {
        Ok(new_text) => {
            if new_text == original {
                let p = draft.path.clone();
                let _ = tokio::task::spawn_blocking(move || std::fs::remove_file(&p)).await;
                app.set_toast(
                    true,
                    crate::v2::i18n::tr(app.lang, "未修改配置", "No changes made"),
                );
            } else {
                // Retain the temp draft on disk until SaveCompleted { ok: true }.
                app.register_external_draft(instance.clone(), kind.clone(), draft.path.clone());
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
            app.set_toast(
                false,
                format!("{err:#} (draft kept: {})", draft.path.display()),
            );
        }
    }
    Ok(())
}

async fn handle_unix_elevation(
    guard: &mut TerminalGuard,
    app: &mut AppState,
    offer: ElevationOffer,
) -> Result<()> {
    if let Err(err) = guard.suspend() {
        app.set_toast(false, format!("Suspend terminal failed: {err:#}"));
        app.send(UiCommand::CancelElevation {
            instance: offer.instance,
            ticket: offer.ticket,
        });
        return Ok(());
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

    if let Err(err) = guard.resume() {
        app.send(UiCommand::CancelElevation {
            instance: offer.instance,
            ticket: offer.ticket,
        });
        return Err(err);
    }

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
    Ok(())
}
