//! Background operations and bounded, reconnecting state subscriptions.
use super::*;
use astra_ipc::progress;
use astra_ipc::progress::Progress;

use crate::client::tasks::Record;
#[derive(Default)]
pub(super) struct TaskView {
    pub(super) viewport_height: std::cell::Cell<u16>,
    pub(super) content_height: std::cell::Cell<u16>,
}
pub(super) struct Jobs(crate::client::jobs::Jobs);
impl std::ops::Deref for Jobs {
    type Target = crate::client::jobs::Jobs;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl std::ops::DerefMut for Jobs {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}
impl Jobs {
    pub(super) fn new(
        socket: &std::path::Path,
        notify: std::sync::Arc<tokio::sync::Notify>,
    ) -> Self {
        Self(crate::client::jobs::Jobs::new(socket, notify))
    }
    pub(super) fn start(&mut self, ui: &mut Ui, action: Action, origin: Option<(Prompt, String)>) {
        if let Err(error) = self.0.check(&action) {
            ui.message = error.to_string();
            return;
        }
        if matches!(&action,Action::Logs(name) if name=="@tui") && ui.tui_viewer.is_none() {
            let viewer = logs::Viewer::new(
                "@tui".into(),
                ui.log_settings.get("@tui").cloned().unwrap_or_default(),
            );
            ui.tui_viewer = Some(viewer);
        }
        let id = self.next + 1;
        let title = action_description(&action);
        if let Some(log) = &self.log {
            log.write("UI task", &format!("#{id} started {title}"));
        }
        if ui.client.tasks.records.len() >= 32 {
            if let Some(index) = ui
                .client
                .tasks
                .records
                .iter()
                .position(|r| r.finished.is_some())
            {
                ui.client.tasks.records.remove(index);
            }
        }
        ui.client.tasks.records.push_back(Record {
            id,
            title,
            started: Instant::now(),
            finished: None,
            events: Default::default(),
        });
        ui.client
            .tasks
            .event(id, Progress::new("Queued", "等待执行；界面可继续操作"));
        let origin_context = crate::client::jobs::Origin {
            selected: ui.selected().map(|r| r.instance.name.clone()),
            view_context: (
                ui.page,
                ui.active_core().map(|row| row.instance.name.clone()),
            ),
            overlay_epoch: ui.overlays.overlay_epoch,
        };
        let input = operations::OperationInput::capture(ui);
        if let Err(error) = self.0.start(input, action, origin, origin_context) {
            ui.message = error.to_string();
        }
    }

    pub(super) async fn poll(&mut self, ui: &mut Ui) -> bool {
        let queue = &mut self.0;
        if ui
            .tasks
            .notice
            .as_ref()
            .is_none_or(|(message, _)| message != &ui.message)
        {
            ui.client.tasks.notice = Some((ui.message.clone(), progress::now_ms()));
            queue.changed = true;
        }
        let mut quit = false;
        let mut index = 0;
        while index < queue.jobs.len() {
            let job = &mut queue.jobs[index];
            if job.progress.has_changed().unwrap_or(false) {
                if let Some(event) = job.progress.borrow_and_update().clone() {
                    queue.changed = true;
                    if let Some(log) = &queue.log {
                        log.write("UI progress", &format!("#{} {}", job.id, event.phase));
                    }
                    ui.client.tasks.event(job.id, event);
                }
            }
            if !job.handle.is_finished() {
                index += 1;
                continue;
            }
            let job = queue.jobs.remove(index);
            job.progress_wake.abort();
            queue.changed = true;
            match job.handle.await {
                Ok(result) => {
                    let failed = result.failed();
                    let message = result.message();
                    ui.client.tasks.event(
                        job.id,
                        Progress::new(if failed { "Failed" } else { "Completed" }, message.clone()),
                    );
                    if let Some(log) = &queue.log {
                        log.write(
                            "UI task",
                            &format!(
                                "#{} {}",
                                job.id,
                                if failed {
                                    "failed (F6 details)"
                                } else {
                                    "completed"
                                }
                            ),
                        );
                    }
                    if let Some(record) =
                        ui.client.tasks.records.iter_mut().find(|r| r.id == job.id)
                    {
                        record.finished = Some(Instant::now());
                    }
                    ui.client.tasks.verdict = Some((message, failed));
                    let selected = ui.selected().map(|r| r.instance.name.clone());
                    let context = (
                        ui.page,
                        ui.active_core().map(|row| row.instance.name.clone()),
                    );
                    let origin = crate::client::jobs::Origin {
                        selected: job.selected,
                        view_context: job.view_context,
                        overlay_epoch: job.overlay_epoch,
                    };
                    let current = crate::client::jobs::Origin {
                        selected,
                        view_context: context,
                        overlay_epoch: ui.overlays.overlay_epoch,
                    };
                    let apply =
                        origin.apply_context(&job.action, &current, ui.tui_viewer.is_some());
                    quit |= ui.apply_operation(result, &job.action, apply);
                }
                Err(error) => {
                    if matches!(&job.action,Action::Logs(name) if name=="@tui")
                        && job.overlay_epoch == ui.overlays.overlay_epoch
                        && ui.tui_viewer.is_some()
                    {
                        ui.tui_viewer = None;
                        ui.message = error.to_string();
                    }
                    ui.client.tasks.verdict = Some((error.to_string(), true));
                    ui.client
                        .tasks
                        .event(job.id, Progress::new("Failed", error.to_string()));
                    if let Some(r) = ui.client.tasks.records.iter_mut().find(|r| r.id == job.id) {
                        r.finished = Some(Instant::now());
                    }
                }
            }
        }
        quit
    }
}
impl Ui {
    pub(super) fn refresh_program_info(&mut self) {
        self.program_info.refresh = true;
    }

    pub(super) fn notice_host_restart(&mut self) {
        self.message =
            t("Host restarted; previous connection targets and paused data were cleared").into();
        self.client.tasks.notice_message(&self.client.message);
    }

    pub(super) fn background_paste(&mut self, text: &str) -> bool {
        if self.client.tasks.details.is_some() {
            return true;
        }
        if let Some(viewer) = &mut self.tui_viewer {
            viewer.paste(text);
            return true;
        }
        false
    }
    pub(super) fn background_key(&mut self, key: event::KeyEvent) -> Option<Input> {
        if key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL {
            return Some(Input::Quit);
        }
        if key.code == KeyCode::F(6) && key.modifiers.is_empty() {
            self.client.tasks.details = if self.client.tasks.details.is_some() {
                None
            } else {
                Some(0)
            };
            return Some(Input::Idle);
        }
        if key.code == KeyCode::F(7) && key.modifiers.is_empty() {
            self.client.tasks.details = None;
            return Some(if self.tui_viewer.take().is_some() {
                Input::Idle
            } else {
                Input::Run(Action::Logs("@tui".into()), None)
            });
        }
        let viewport = self.task_view.viewport_height.get();
        let max_scroll = self.task_view.content_height.get().saturating_sub(viewport);
        if let Some(scroll) = &mut self.client.tasks.details {
            match key.code {
                KeyCode::Esc => self.client.tasks.details = None,
                KeyCode::Up => *scroll = scroll.saturating_sub(1),
                KeyCode::Down => *scroll = scroll.saturating_add(1).min(max_scroll),
                KeyCode::PageUp => *scroll = scroll.saturating_sub(viewport.max(1)),
                KeyCode::PageDown => {
                    *scroll = scroll.saturating_add(viewport.max(1)).min(max_scroll)
                }
                KeyCode::Home => *scroll = 0,
                KeyCode::End => *scroll = max_scroll,
                _ => {}
            }
            return Some(Input::Idle);
        }
        if let Some(viewer) = &mut self.tui_viewer {
            match viewer.key(key) {
                logs::Command::Close => self.tui_viewer = None,
                logs::Command::Reconnect => {
                    return Some(Input::Run(Action::Logs("@tui".into()), None))
                }
                command @ logs::Command::Session(_) => {
                    return Some(self.client.frontend_log_command(command))
                }
                _ => {}
            }
            return Some(Input::Idle);
        }
        None
    }
    pub(super) fn render_background(&self, f: &mut Frame<'_>) {
        let area = f.area();
        if let Some(viewer) = &self.tui_viewer {
            // The task status owns the final row. Keep it outside the log
            // viewport so it cannot erase the log shortcuts and bottom border.
            let log_area = ratatui::layout::Rect {
                height: area.height.saturating_sub(1),
                ..area
            };
            f.render_widget(Clear, log_area);
            crate::logs::render(viewer, f, log_area);
            self.hits.borrow_mut().clear();
        }
        if let Some(scroll) = self.client.tasks.details {
            let mut lines = Vec::new();
            self.task_view
                .viewport_height
                .set(area.height.saturating_sub(2));
            for record in self.client.tasks.records.iter().rev() {
                let status = if record.finished.is_some() {
                    crate::kit::widgets::badge(t("Finished"), crate::kit::theme::Tone::Success)
                } else {
                    crate::kit::widgets::badge(
                        &format!("{} {}", self.spinner(), t("Running")),
                        crate::kit::theme::Tone::Warning,
                    )
                };
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("#{} {} ", record.id, record.title),
                        Style::default().add_modifier(ratatui::style::Modifier::BOLD),
                    ),
                    status,
                ]));
                for event in &record.events {
                    let line = if let Some((stamp, rest)) = event.split_once(' ') {
                        if stamp.len() >= 8
                            && stamp.as_bytes().get(2) == Some(&b':')
                            && stamp.as_bytes().get(5) == Some(&b':')
                        {
                            Line::from(vec![
                                Span::styled(format!("{stamp} "), crate::kit::theme::label()),
                                Span::raw(rest.to_owned()),
                            ])
                        } else {
                            Line::from(event.as_str())
                        }
                    } else {
                        Line::from(event.as_str())
                    };
                    lines.push(line);
                }
                lines.push(Line::from(""));
            }
            f.render_widget(Clear, area);
            let content = Paragraph::new(lines).wrap(Wrap { trim: false });
            let content_height = content
                .line_count(area.width.saturating_sub(2).max(1))
                .min(u16::MAX as usize) as u16;
            self.task_view.content_height.set(content_height);
            let scroll =
                scroll.min(content_height.saturating_sub(self.task_view.viewport_height.get()));
            let mut hints = vec![Span::raw(" ")];
            hints.extend(crate::theme::key_hints_fit(
                t("F6 / Esc back · ↑↓ scroll"),
                area.width.saturating_sub(4) as usize,
                t("F1 more"),
            ));
            hints.push(Span::raw(" "));
            let block = crate::kit::Panel::new(format!(" {} ", t("Task details")))
                .focused(true)
                .hints(Line::from(hints))
                .block();
            f.render_widget(content.scroll((scroll, 0)).block(block), area);
            self.hits.borrow_mut().clear();
            self.hit(
                ratatui::layout::Rect::new(area.x, area.y, area.width, 1),
                dashboard::Target::Back,
            );
        } else if area.height > 0 {
            let status =
                ratatui::layout::Rect::new(area.x, area.y + area.height - 1, area.width, 1);
            if self.prompt.is_none() {
                self.hit(status, dashboard::Target::TaskDetails);
            }
            if let Some(line) = self.toast_line(status.width) {
                f.render_widget(Paragraph::new(line), status);
            } else {
                f.render_widget(Paragraph::new(self.status_line(status.width)), status);
            }
        }
    }
}

impl Ui {
    fn toast_line(&self, width: u16) -> Option<Line<'static>> {
        use crate::client::undo::ToastKind;
        use crate::kit::theme::Tone;
        let toast = self.client.toast.as_ref()?;
        let now = Instant::now();
        if toast.expires_at.is_some_and(|at| now >= at) {
            return None;
        }
        let (icon, tone) = match toast.kind {
            ToastKind::Info => ("•", Tone::Info),
            ToastKind::Success | ToastKind::TransientUndo | ToastKind::PersistentRollback => {
                ("✓", Tone::Success)
            }
            ToastKind::Warning => ("!", Tone::Warning),
            ToastKind::Error => ("✕", Tone::Danger),
        };
        let hint = match toast.kind {
            ToastKind::TransientUndo => self
                .client
                .transient_undo_remaining_secs()
                .map(|secs| format!("[u] 撤销切换 ({secs}s)"))
                .or_else(|| toast.action_hint.clone()),
            _ => toast.action_hint.clone(),
        }
        .unwrap_or_default();
        let right = if hint.is_empty() {
            String::new()
        } else {
            format!(" {hint} ")
        };
        let right_w = crate::kit::text::width(&right);
        let room = (width as usize).saturating_sub(right_w);
        let left_text =
            crate::kit::text::truncate_cells(&format!(" {icon} {}", toast.message), room, "…");
        let pad = room.saturating_sub(crate::kit::text::width(&left_text));
        let mut spans = vec![
            Span::styled(left_text, Style::default().fg(tone.color())),
            Span::raw(" ".repeat(pad)),
        ];
        if !right.is_empty() {
            spans.push(Span::styled(
                right,
                Style::default()
                    .fg(crate::kit::theme::FOCUS)
                    .add_modifier(ratatui::style::Modifier::BOLD),
            ));
        }
        Some(Line::from(spans))
    }

    /// One line for what just happened: a running task, else the latest result.
    /// Fresh results are bright, older ones fade; time and F6 sit on the right.
    fn status_line(&self, width: u16) -> Line<'static> {
        use crate::kit::theme::Tone;
        use crate::theme::MUTED;
        if width == 0 {
            return Line::default();
        }
        let running = self
            .tasks
            .records
            .iter()
            .rev()
            .find(|r| r.finished.is_none());
        let (icon, text, color, stamp) = if let Some(record) = running {
            // Events read "HH:MM:SS.mmm phase · detail"; the clock is shown on the right.
            let event = record.events.back().map(String::as_str).unwrap_or_default();
            let event = event.split_once(' ').map_or(event, |(_, rest)| rest);
            (
                self.spinner(),
                format!(
                    "{} · {} · {:.1}s",
                    record.title,
                    event,
                    record.started.elapsed().as_secs_f64()
                ),
                Tone::Warning.color(),
                None,
            )
        } else {
            let message = self.operation_text().replace(['\n', '\r'], " ");
            let notice = self
                .tasks
                .notice
                .as_ref()
                .filter(|(m, _)| t(m) == message || m == &message);
            let age = notice.map(|(_, ms)| progress::now_ms().saturating_sub(*ms));
            let failed = match &self.client.tasks.verdict {
                Some((verdict, failed)) if verdict == &message || t(verdict) == message => {
                    Some(*failed)
                }
                _ => None,
            };
            let tone = match failed {
                Some(true) => Tone::Danger,
                Some(false) => Tone::Success,
                None => crate::theme::outcome_tone(&message),
            };
            let icon = if tone == Tone::Warning {
                "⟳"
            } else {
                tone.icon()
            };
            // Results older than a few seconds recede so a new one draws the eye.
            let color = if age.is_some_and(|age| age > 6000) && tone != Tone::Danger {
                MUTED
            } else {
                tone.color()
            };
            (icon, message, color, notice.map(|(_, ms)| *ms))
        };
        let mut right = String::new();
        if let Some(ms) = stamp {
            // Seconds are enough here; F6 keeps the full timestamps.
            right.push_str(
                &crate::tui_log::stamp(ms)
                    .chars()
                    .take(8)
                    .collect::<String>(),
            );
            right.push_str(" · ");
        }
        right.push_str(t("F6 details"));
        let right = format!(" {right} ");
        let right_width = crate::kit::text::width(&right);
        let room = (width as usize).saturating_sub(right_width);
        if text.is_empty() {
            if room == 0 {
                return Line::from(crate::theme::key_hints(&crate::kit::text::truncate_cells(
                    &right,
                    width as usize,
                    "",
                )));
            }
            let mut spans = vec![Span::raw(" ".repeat(room))];
            spans.extend(crate::theme::key_hints(&right));
            return Line::from(spans);
        }
        if room == 0 {
            let left =
                crate::kit::text::truncate_cells(&format!(" {icon} {text}"), width as usize, "…");
            return Line::from(Span::styled(left, Style::default().fg(color)));
        }
        let left = crate::kit::text::truncate_cells(&format!(" {icon} {text}"), room, "…");
        let pad = room.saturating_sub(crate::kit::text::width(&left));
        let mut spans = vec![
            Span::styled(left, Style::default().fg(color)),
            Span::raw(" ".repeat(pad)),
        ];
        spans.extend(crate::theme::key_hints(&right));
        Line::from(spans)
    }
}

#[cfg(test)]
struct Feed(crate::client::feeds::Feed<RowsSnapshot>);
#[cfg(test)]
impl Feed {
    fn instances(socket: PathBuf) -> Self {
        Self(crate::client::feeds::Feed::instances(
            socket,
            Default::default(),
        ))
    }
    fn take(&mut self) -> Option<Result<RowsSnapshot, String>> {
        self.0.take()
    }
}
pub(super) struct Feeds(crate::client::feeds::Feeds);
impl std::ops::Deref for Feeds {
    type Target = crate::client::feeds::Feeds;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl Feeds {
    pub(super) fn new(
        socket: &std::path::Path,
        notify: std::sync::Arc<tokio::sync::Notify>,
    ) -> Self {
        Self(
            crate::client::feeds::Feeds::new(socket, notify)
                .with_local_build_info(astra_platform::build_info!()),
        )
    }
    pub(super) async fn poll(&mut self, ui: &mut Ui) -> bool {
        let group = ui.overview_group_cursor();
        let update = self.0.poll(&mut ui.client).await;
        if update.host_restarted {
            ui.notice_host_restart();
        }
        if update.live_reset {
            ui.live_view = Default::default();
            ui.overview_cursor = 0;
        } else if update.runtime_updated {
            ui.sync_overview_cursor(group);
        }
        update.changed
    }
}

#[cfg(test)]
#[path = "../test/ui_background_test.rs"]
mod tests;

#[cfg(test)]
#[path = "../test/ui_background_view_test.rs"]
mod view_tests;
