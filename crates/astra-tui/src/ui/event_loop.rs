use super::*;
use futures_util::StreamExt;

pub(super) async fn run_local(
    socket: PathBuf,
    context: crate::windows::Context,
    launch: crate::windows::Launch,
) -> Result<()> {
    let mut ui = Box::new(Ui::new());
    ui.client.state_dir = context.home.clone();
    // Preferences are per user, shared by every launch and remote target.
    ui.load_preferences(context.home.join(settings::FILE));
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    ui.load_startup_context(&context);
    let mut startup = startup::Instances::new();
    ui.client.page = ui.client.preferences.start_page.page();
    if let Some(view) = launch.view {
        if let Some(page) = view.page() {
            ui.client.page = page;
        }
    }
    if let Some(home) = socket.parent() {
        crate::client::tui_log::begin_session(home);
    }
    let mut initial = Some(launch);
    ui.mouse_request = None;
    let mut screen = TerminalSession::enter(TerminalOptions {
        mouse: ui.client.preferences.mouse,
        bracketed_paste: true,
    })?;
    let mut terminal = crate::kit::frame::screen()?;
    let mut jobs = background::Jobs::new(&socket, ui.notify.clone());
    let mut feeds = background::Feeds::new(&socket, ui.notify.clone());
    if let Some(name) = ui.active_log.clone() {
        jobs.start(&mut ui, Action::Logs(name), None);
    }
    let mut events = Some(event::EventStream::new());
    let mut refresh_interval = tokio::time::interval(crate::UI_REFRESH_INTERVAL);
    refresh_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut redraw = true;
    let mut refresh = true;
    let mut last_frame = Instant::now() - Duration::from_secs(1);
    let mut last_notice = (ui.client.message.clone(), false);
    let mut last_health = (ui.runtime_health(), ui.runtime_rates_available());
    let mut attempted_nodes: Option<(String, Option<std::path::PathBuf>)> = None;
    let mut attempted_routing: Option<String> = None;
    let shutdown = astra_platform::platform::shutdown_signal();
    tokio::pin!(shutdown);
    // Keep errors as loop outcomes so every exit reaches terminal restore.
    // Avoid wrapping this large event loop in another async future (Windows stack budget).
    let outcome = 'ui: loop {
        if refresh {
            redraw |= ui.poll_terminal_scan().await;
            redraw |= feeds.poll(&mut ui).await;
            redraw |= ui.client.poll_dns_query(&socket);
            if feeds.ready {
                if let Some(launch) = initial.take() {
                    if let Some(action) = ui.apply_launch(&launch) {
                        match &action {
                            Action::ReadNodes { name, path } => {
                                attempted_nodes = Some((name.clone(), path.clone()));
                            }
                            Action::ReadRouting(name) => {
                                attempted_routing = Some(name.clone());
                            }
                            _ => {}
                        }
                        jobs.start(&mut ui, action, None);
                    }
                }
            }
            let quit = jobs.poll(&mut ui).await;
            #[cfg(windows)]
            {
                redraw |= ui.poll_service_change().await;
            }
            if !quit && !ui.client.tasks.running() {
                if let Some(action) = ui.take_pending_action() {
                    jobs.start(&mut ui, action, None);
                    redraw = true;
                }
            }
            if ui.quit_after_save && !ui.client.tasks.running() {
                if ui.overlays.operation_failed || ui.prompt.is_some() {
                    ui.quit_after_save = false;
                } else {
                    match ui.save_next_dirty_draft() {
                        Ok(Some(action)) => {
                            jobs.start(&mut ui, action, None);
                            redraw = true;
                        }
                        Ok(None) => {
                            ui.quit_after_save = false;
                            ui.quit_confirmed = true;
                            break 'ui Ok(());
                        }
                        Err(error) => {
                            ui.quit_after_save = false;
                            ui.notify_error(format!("{error:#}"));
                            redraw = true;
                        }
                    }
                }
            }
            if !quit {
                if let Some(action) = startup.poll(&mut ui, &socket, feeds.ready).await {
                    jobs.start(&mut ui, action, None);
                    redraw = true;
                }
            }
            if ui.page != shell::PROXIES
                || ui.proxies.subview != crate::client::proxies::ProxiesSubview::Sources
            {
                attempted_nodes = None;
            } else if let Some(editor) = &ui.node_editor {
                if ui.active_node_source.is_none() || editor.source_path == ui.active_node_source {
                    attempted_nodes = Some((editor.name.clone(), editor.source_path.clone()));
                }
            }
            if ui.page == shell::PROXIES
                && ui.proxies.subview == crate::client::proxies::ProxiesSubview::Sources
                && ui.node_editor.is_none()
                && feeds.ready
                && ui.editor.is_none()
                && ui.prompt.is_none()
            {
                let key = ui
                    .active_core()
                    .map(|row| (row.instance.name.clone(), ui.active_node_source.clone()));
                if key.is_some() && key != attempted_nodes {
                    attempted_nodes = key;
                    if let Input::Run(action, origin) = ui.ensure_node_editor() {
                        jobs.start(&mut ui, action, origin.map(|origin| *origin));
                        redraw = true;
                    }
                }
            }
            if ui.page != shell::RULES {
                attempted_routing = None;
            } else if let Some(editor) = &ui.rule_editor {
                attempted_routing = Some(editor.name.clone());
            } else if feeds.ready && ui.editor.is_none() && ui.prompt.is_none() {
                let active_name = ui.active_core().map(|row| row.instance.name.clone());
                if active_name.is_some() && active_name != attempted_routing {
                    attempted_routing = active_name;
                    if let Input::Run(action, origin) = ui.ensure_rule_editor() {
                        jobs.start(&mut ui, action, origin.map(|origin| *origin));
                        redraw = true;
                    }
                }
            }
            if ui.page == shell::RULES {
                if let Some(hash) = ui.rule_text_hash() {
                    if ui
                        .rules
                        .dry_run
                        .should_dispatch(hash, Instant::now())
                    {
                        ui.rules.dry_run.last_checked_hash = Some(hash);
                        if let Input::Run(action, origin) = ui.client.trigger_dry_run_save() {
                            jobs.start(&mut ui, action, origin.map(|origin| *origin));
                            redraw = true;
                        }
                    }
                } else if ui.rules.dry_run.last_checked_hash.is_some() {
                    ui.rules.dry_run = Default::default();
                    redraw = true;
                }
            }
            redraw |= ui.client.expire_transient_undo();
            let changed = jobs.take_changed();
            redraw |= changed;
            if quit {
                if !ui.quit_confirmed
                    && ui.has_unsaved_drafts()
                    && !matches!(ui.prompt, Some(Prompt::QuitUnsaved))
                {
                    ui.prompt(Prompt::QuitUnsaved);
                    redraw = true;
                } else {
                    break 'ui Ok(());
                }
            }
            if let Some(view) = &mut ui.client.overlays.diagnostics {
                redraw |= view.poll();
                ui.client.remember_exit_ips();
            }
            redraw |= ui.client.poll_exit_probe(&socket);
            if let Some(view) = &mut ui.overlays.monitor {
                redraw |= view.poll(&socket).await;
            }
            for viewer in [&mut ui.client.viewer, &mut ui.client.tui_viewer]
                .into_iter()
                .flatten()
            {
                let revision = viewer.revision();
                viewer.poll();
                redraw |= revision != viewer.revision();
            }
            // One redraw when a successful notice recedes, never a permanent idle timer.
            let notice = (ui.client.message.clone(), ui.client.tasks.notice_is_old());
            redraw |= notice != last_notice;
            last_notice = notice;
            let health = (ui.runtime_health(), ui.runtime_rates_available());
            redraw |= health != last_health;
            last_health = health;
            refresh = false;
        }
        if redraw && last_frame.elapsed() >= ui.frame_interval {
            ui.sync_overlays();
            if let Err(error) = ui.draw(&mut terminal) {
                break Err(error);
            }
            last_frame = Instant::now();
            redraw = false;
        }
        let spinner = ui.client.tasks.running()
            && ui.motion_mode() == crate::client::preferences::MotionMode::Normal;
        let scheduled = redraw || spinner;
        let frame_time = if scheduled {
            ui.frame_interval
        } else {
            Duration::from_millis(80)
        };
        let deadline = tokio::time::Instant::from_std(last_frame + frame_time);
        let connection_expiry = ui.next_connection_expiry();
        let connection_deadline = tokio::time::Instant::from_std(
            connection_expiry.unwrap_or_else(|| Instant::now() + Duration::from_secs(3600)),
        );
        let notice_expiry = ui.next_notice_expiry();
        let notice_deadline = tokio::time::Instant::from_std(
            notice_expiry.unwrap_or_else(|| Instant::now() + Duration::from_secs(3600)),
        );
        let toast_expiry = ui
            .client
            .toast
            .as_ref()
            .and_then(|t| t.expires_at)
            .or_else(|| ui.client.transient_undo.as_ref().map(|u| u.expires_at));
        let toast_deadline = tokio::time::Instant::from_std(
            toast_expiry.unwrap_or_else(|| Instant::now() + Duration::from_secs(3600)),
        );
        let event = tokio::select! {
            result = &mut shutdown => break 'ui result.map_err(Into::into),
            event = events.as_mut().expect("terminal input is attached").next() => {
                match event {
                    Some(Ok(event)) => event,
                    Some(Err(error)) => break 'ui Err(error.into()),
                    None => break 'ui Ok(()),
                }
            }
            _ = ui.notify.notified() => { refresh = true; continue; }
            _ = refresh_interval.tick() => { refresh = true; continue; }
            _ = tokio::time::sleep_until(connection_deadline), if connection_expiry.is_some() => {
                redraw |= ui.expire_connection_highlights();
                continue;
            }
            _ = tokio::time::sleep_until(notice_deadline), if notice_expiry.is_some() => {
                redraw |= ui.expire_notices();
                continue;
            }
            _ = tokio::time::sleep_until(toast_deadline), if toast_expiry.is_some() => {
                redraw |= ui.client.expire_transient_undo();
                continue;
            }
            _ = tokio::time::sleep_until(deadline), if scheduled => { redraw = true; continue; }
        };
        redraw = true;
        let input = match event {
            Event::Paste(text) => {
                ui.paste(&text);
                Input::Idle
            }
            Event::Key(key) if key.kind != KeyEventKind::Release => ui.key(key),
            Event::Mouse(mouse) => ui.mouse(mouse),
            _ => Input::Idle,
        };
        let quit = match input {
            Input::Frontend(_) => unreachable!("TUI commands consume their presentation effects"),
            Input::Quit => {
                if !ui.quit_confirmed
                    && ui.has_unsaved_drafts()
                    && !matches!(ui.prompt, Some(Prompt::QuitUnsaved))
                {
                    ui.prompt(Prompt::QuitUnsaved);
                    false
                } else {
                    true
                }
            }
            Input::Run(action, origin) => {
                if let Action::PrepareElevation { name, expected_pid } = action {
                    // sudo needs the real terminal, so this step cannot run as a
                    // background job; the wait for the new core can.
                    drop(events.take());
                    elevate(
                        &mut ui,
                        &mut jobs,
                        &socket,
                        name,
                        expected_pid,
                        &mut terminal,
                        &mut screen,
                    )
                    .await;
                    if let Err(error) = screen.resume() {
                        break Err(error.into());
                    }
                    events = Some(event::EventStream::new());
                } else {
                    jobs.start(&mut ui, action, origin.map(|origin| *origin));
                }
                false
            }
            Input::Idle => false,
            Input::ExternalEditor => {
                drop(events.take());
                let result = (|| -> Result<()> {
                    let command = crate::external_editor::command()?;
                    let (draft, directory) =
                        ui.prepare_external(&crate::protocol::session_home(&context.home)?)?;
                    let launched = (|| -> Result<()> {
                        screen.suspend()?;
                        crate::external_editor::launch(&command, &draft, &directory)
                    })();
                    // Always restore the TUI, including when the executable cannot start.
                    screen.resume()?;
                    terminal.backend_mut().writer_mut().invalidate();
                    launched?;
                    ui.read_external()
                })();
                if let Err(error) = screen.resume() {
                    break Err(error.into());
                }
                events = Some(event::EventStream::new());
                if let Err(error) = result {
                    ui.notify_error(format!("{error:#}"));
                }
                false
            }
        };
        if let Some(mouse) = ui.mouse_request.take() {
            if let Err(error) = screen.set_mouse(mouse) {
                ui.client.message = format!("{error:#}");
            }
        }
        refresh = true;
        if quit {
            break Ok(());
        }
    };
    drop(events.take());
    match (outcome, screen.suspend()) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) => Err(error),
        (Ok(()), Err(restore)) => Err(restore.into()),
        (Err(error), Err(restore)) => Err(anyhow::anyhow!("{error:#}; terminal restore: {restore:#}")),
    }
}
