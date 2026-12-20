//! The panel docked on the right edge: scheduled jobs (and, later, the file manager).
//! A child of the root module so it can read the view's private state.

use gpui_kit::{
    Context, Div, div,
    prelude::{InteractiveElement as _, ParentElement as _, Styled as _},
    px, rgb,
};
use trm_proto::{CronJobInfo, CronMode, CronRunInfo, CronRunStatus, ProjectId};

use super::{
    BAR_COLOR, FOCUS_COLOR, MouseButton, MouseDownEvent, SIDEBAR_COLOR, TAB_ACTIVE_COLOR,
    TAB_BAR_HEIGHT, TEXT_COLOR, TerminalView,
};
use crate::cron::{relative, run_line};

pub const DOCK_WIDTH: f32 = 340.0;
/// Runs listed under the jobs.
const RUNS_SHOWN: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dock {
    Cron,
    Files,
}

impl Dock {
    pub fn title(self) -> &'static str {
        match self {
            Dock::Cron => "SCHEDULED JOBS",
            Dock::Files => "FILES",
        }
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn run_color(status: CronRunStatus) -> u32 {
    match status {
        CronRunStatus::Running => 0x3b82f6,
        CronRunStatus::Succeeded => 0x22c55e,
        CronRunStatus::Failed => 0xef4444,
        CronRunStatus::Skipped => 0x888888,
    }
}

fn small_button(label: &'static str) -> Div {
    div()
        .flex_none()
        .px(px(6.0))
        .h(px(20.0))
        .flex()
        .items_center()
        .text_size(px(11.0))
        .text_color(rgb(TEXT_COLOR))
        .bg(rgb(BAR_COLOR))
        .cursor_pointer()
        .child(label)
}

impl TerminalView {
    /// The docked panel, framed with its title.
    pub(super) fn dock_panel(&self, dock: Dock, cx: &mut Context<Self>) -> Div {
        let body = match dock {
            Dock::Cron => self.cron_panel(cx),
            Dock::Files => self.files_panel(cx),
        };
        div()
            .flex_none()
            .w(px(DOCK_WIDTH))
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(SIDEBAR_COLOR))
            .child(
                div()
                    .flex_none()
                    .h(px(TAB_BAR_HEIGHT))
                    .px(px(12.0))
                    .flex()
                    .items_center()
                    .text_size(px(11.0))
                    .text_color(rgb(TEXT_COLOR))
                    .child(dock.title()),
            )
            .child(body)
    }

    fn cron_panel(&self, cx: &mut Context<Self>) -> Div {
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
            .cron_selected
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
                            this.cron_selected = Some(id);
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

        let mut body = div().flex_1().flex().flex_col().overflow_hidden().child(
            div().flex_none().px(px(12.0)).py(px(6.0)).child(
                small_button("+ new job").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                        this.open_cron_form(project);
                        cx.notify();
                    }),
                ),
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

    fn files_panel(&self, _cx: &mut Context<Self>) -> Div {
        div()
            .px(px(12.0))
            .py(px(8.0))
            .text_size(px(12.0))
            .text_color(rgb(TEXT_COLOR))
            .child("The file manager is not available yet.")
    }
}
