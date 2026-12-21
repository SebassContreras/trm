//! Dockable Cron (project) panel for the workbench.

use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    App, Context, Div, EventEmitter, FocusHandle, Focusable, IntoElement, MouseButton,
    MouseDownEvent, Render, Window,
    component::dock::{BasePanel, Panel, PanelEvent},
    div,
    prelude::{InteractiveElement as _, ParentElement as _, Styled as _},
    px, rgb,
};
use trm_proto::{CronJobId, CronJobInfo, CronMode, CronRunInfo, CronRunStatus, ProjectId};

use super::{catalogue::CRON_PROJECT_PANEL_NAME, small_button, unix_now};
use crate::{
    FOCUS_COLOR, SIDEBAR_COLOR, TAB_ACTIVE_COLOR, TEXT_COLOR,
    client::Handle,
    cron::{relative, run_line},
};

const RUNS_SHOWN: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CronFormRequest {
    NewJob(Option<ProjectId>),
    SetTimezone,
}

fn run_color(status: CronRunStatus) -> u32 {
    match status {
        CronRunStatus::Running => 0x3b82f6,
        CronRunStatus::Succeeded => 0x22c55e,
        CronRunStatus::Failed => 0xef4444,
        CronRunStatus::Skipped => 0x888888,
    }
}

pub struct CronPanel {
    handle: Handle,
    focus: FocusHandle,
    selected: Option<CronJobId>,
    form_request: Rc<Cell<Option<CronFormRequest>>>,
}

impl CronPanel {
    pub fn new(
        handle: Handle,
        form_request: Rc<Cell<Option<CronFormRequest>>>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            handle,
            focus: cx.focus_handle(),
            selected: None,
            form_request,
        }
    }
}

impl BasePanel for CronPanel {
    fn panel_name(&self) -> &'static str {
        CRON_PROJECT_PANEL_NAME
    }

    fn closable(&self, _: &App) -> bool {
        true
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for CronPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Cron (project)"
    }
}

impl EventEmitter<PanelEvent> for CronPanel {}

impl Focusable for CronPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for CronPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (project, jobs, runs): (Option<ProjectId>, Vec<CronJobInfo>, Vec<CronRunInfo>) =
            self.handle.read(|m| {
                let project = m.active_tab_info().map(|t| t.project);
                let jobs = m
                    .cron_jobs
                    .iter()
                    .filter(|j| Some(j.project) == project)
                    .cloned()
                    .collect();
                (project, jobs, m.cron_runs.clone())
            });
        let now = unix_now();
        let selected = self
            .selected
            .filter(|id| jobs.iter().any(|j| j.id == *id));

        let job_rows: Vec<Div> = jobs
            .iter()
            .map(|job| {
                let id = job.id;
                let mode = match job.mode {
                    CronMode::Background => "background",
                    CronMode::PersistentPane => "pane",
                };
                let when = match (job.enabled, job.next_run) {
                    (true, Some(next)) => format!("next {}", relative(now, next)),
                    _ => "disabled".to_owned(),
                };
                let is_selected = selected == Some(id);
                div()
                    .flex_none()
                    .px(px(12.0))
                    .py(px(6.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .bg(rgb(if is_selected {
                        TAB_ACTIVE_COLOR
                    } else {
                        SIDEBAR_COLOR
                    }))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                            this.selected = Some(id);
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(rgb(if job.enabled {
                                        0xffffff
                                    } else {
                                        TEXT_COLOR
                                    }))
                                    .child(job.name.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(TEXT_COLOR))
                                    .child(format!("{} · {mode} · {when}", job.schedule)),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .flex_row()
                            .gap(px(4.0))
                            .child(
                                small_button(if job.enabled { "on" } else { "off" }).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                        this.handle.cron_toggle(id);
                                        cx.stop_propagation();
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(small_button("x").on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                    this.handle.cron_delete(id);
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )),
                    )
            })
            .collect();

        let shown_runs: Vec<&CronRunInfo> = runs
            .iter()
            .filter(|r| match selected {
                Some(id) => r.job == id,
                None => jobs.iter().any(|j| j.id == r.job),
            })
            .take(RUNS_SHOWN)
            .collect();
        let run_rows: Vec<Div> = shown_runs
            .into_iter()
            .map(|run| {
                let pane = run.pane;
                let row = div()
                    .flex_none()
                    .px(px(12.0))
                    .py(px(3.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(11.0))
                    .text_color(rgb(TEXT_COLOR))
                    .child(
                        div()
                            .flex_none()
                            .size(px(7.0))
                            .rounded_full()
                            .bg(rgb(run_color(run.status))),
                    )
                    .child(div().overflow_hidden().child(run_line(run, now)));
                match pane {
                    Some(pane) => row.cursor_pointer().on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                            this.handle.show_pane(pane);
                            cx.notify();
                        }),
                    ),
                    None => row,
                }
            })
            .collect();

        let heading = |text: &'static str| {
            div()
                .flex_none()
                .px(px(12.0))
                .pt(px(10.0))
                .pb(px(4.0))
                .text_size(px(11.0))
                .text_color(rgb(FOCUS_COLOR))
                .child(text)
        };
        let empty = |text: &'static str| {
            div()
                .px(px(12.0))
                .py(px(4.0))
                .text_size(px(12.0))
                .text_color(rgb(TEXT_COLOR))
                .child(text)
        };

        let zone = self
            .handle
            .read(|m| m.timezone.clone())
            .unwrap_or_else(|| "…".to_owned());
        let mut body = div()
            .size_full()
            .bg(rgb(SIDEBAR_COLOR))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                div()
                    .flex_none()
                    .px(px(12.0))
                    .py(px(6.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(small_button("+ new job").on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                            this.form_request.set(Some(CronFormRequest::NewJob(project)));
                            cx.notify();
                        }),
                    ))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(TEXT_COLOR))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                    this.form_request.set(Some(CronFormRequest::SetTimezone));
                                    cx.notify();
                                }),
                            )
                            .child(format!("daily times in {zone} · change")),
                    ),
            );
        body = if job_rows.is_empty() {
            body.child(empty("No jobs in this project yet."))
        } else {
            body.child(heading("JOBS")).children(job_rows)
        };
        body = body.child(heading("RECENT RUNS"));
        if run_rows.is_empty() {
            body.child(empty("Nothing has run yet."))
        } else {
            body.children(run_rows)
        }
    }
}
