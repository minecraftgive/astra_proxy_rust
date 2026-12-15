//! Background operations, reconnecting state feeds, and Tasks bottom drawer (DESIGN.md §4).
use super::shell::Target;
use super::*;
use crate::client::tasks::Record;
use crate::kit::overlay::{drawer_rect, render_overlay_box};
use crate::kit::theme::Tone;
use crate::kit::tokens::{self, Role};
use astra_ipc::progress::{self, Progress};
use ratatui::{layout::Rect, style::Modifier};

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
            .event(id, Progress::new("Queued", t("Queued")));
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
                        Progress::new(
                            if failed { "Failed" } else { "Completed" },
                            message.clone(),
                        ),
                    );
                    if !message.is_empty() {
                        ui.client.push_event(
                            if failed {
                                crate::client::state::UiEventLevel::Danger
                            } else {
                                crate::client::state::UiEventLevel::Success
                            },
                            message.clone(),
                        );
                    }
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
                    ui.client.tasks.verdict = Some((error.to_string(), true));
                    ui.client
                        .tasks
                        .event(job.id, Progress::new("Failed", error.to_string()));
                    ui.client.push_event(
                        crate::client::state::UiEventLevel::Danger,
                        error.to_string(),
                    );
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
    pub(super) fn notice_host_restart(&mut self) {
        self.message =
            t("Host restarted; previous connection targets and paused data were cleared").into();
        self.client.tasks.notice_message(&self.client.message);
        self.client.push_event(
            crate::client::state::UiEventLevel::Warning,
            self.client.message.clone(),
        );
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

    /// Render the Tasks bottom drawer (F6) and TUI log drawer (if open).
    pub(super) fn render_background(&self, f: &mut Frame<'_>) {
        let area = f.area();
        if let Some(viewer) = &self.tui_viewer {
            let drawer = drawer_rect(area);
            let inner = render_overlay_box(
                f,
                drawer,
                t("TUI log"),
                Role::Accent,
                Some(Line::from(crate::theme::key_hints(t("Esc close")))),
            );
            if inner.width > 0 && inner.height > 0 {
                crate::logs::render_embedded(viewer, f, inner);
            }
            self.hits.borrow_mut().clear();
        }
        if let Some(scroll) = self.client.tasks.details {
            let drawer = drawer_rect(area);
            let pal = tokens::active();
            let raised = pal.raised_style();
            let hints = Line::from(crate::theme::key_hints(t("F6 / Esc close · ↑↓ scroll")));
            let inner = render_overlay_box(f, drawer, t("Tasks"), Role::Accent, Some(hints));
            self.task_view.viewport_height.set(inner.height);
            if inner.width == 0 || inner.height == 0 {
                return;
            }
            let mut lines = Vec::new();
            if self.client.tasks.records.is_empty() {
                lines.push(Line::styled(
                    format!(" {}", t("No background tasks")),
                    raised.patch(pal.fg(Role::TextFaint)),
                ));
            }
            for record in self.client.tasks.records.iter().rev() {
                let status = if record.finished.is_some() {
                    crate::kit::badge::badge(t("Done"), Tone::Success)
                } else {
                    crate::kit::badge::badge(
                        &format!("{} {}", self.spinner(), t("Running")),
                        Tone::Warning,
                    )
                };
                lines.push(Line::from(vec![
                    Span::styled(
                        format!(" #{} {} ", record.id, record.title),
                        raised.add_modifier(Modifier::BOLD),
                    ),
                    status,
                ]));
                for event in &record.events {
                    let line = if let Some((stamp, rest)) = event.split_once(' ') {
                        Line::from(vec![
                            Span::styled(
                                format!("   {stamp} "),
                                raised.patch(pal.fg(Role::TextFaint)),
                            ),
                            Span::styled(rest.to_owned(), raised.patch(pal.fg(Role::TextMuted))),
                        ])
                    } else {
                        Line::styled(format!("   {event}"), raised.patch(pal.fg(Role::TextMuted)))
                    };
                    lines.push(line);
                }
            }
            let content = Paragraph::new(lines).style(raised).wrap(Wrap { trim: false });
            let content_height = content
                .line_count(inner.width.max(1))
                .min(u16::MAX as usize) as u16;
            self.task_view.content_height.set(content_height);
            let clamped = scroll.min(content_height.saturating_sub(inner.height));
            f.render_widget(content.scroll((clamped, 0)), inner);
            self.hits.borrow_mut().clear();
            self.hit(Rect::new(drawer.x, drawer.y, drawer.width, 1), Target::Back);
        }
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
        let update = self.0.poll(&mut ui.client).await;
        if update.host_restarted {
            ui.notice_host_restart();
        }
        if update.live_reset {
            ui.overview_cursor = 0;
        }
        update.changed
    }
}
