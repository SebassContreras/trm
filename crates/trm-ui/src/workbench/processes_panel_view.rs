//! Dockable Processes panel for the workbench.

use gpui_kit::{
    App, Context, Div, EventEmitter, FocusHandle, Focusable, IntoElement, MouseButton,
    MouseDownEvent, Render, Window,
    component::dock::{BasePanel, Panel, PanelEvent},
    div,
    prelude::{
        InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _, Styled as _,
    },
    px, rgb,
};

use super::{catalogue::PROCESSES_PANEL_NAME, small_button, tool_panel::ToolPanel, unix_now};
use crate::{
    BAR_COLOR, DANGER_COLOR, SIDEBAR_COLOR, TAB_ACTIVE_COLOR, TEXT_COLOR,
    client::Handle,
    processes_panel::{self, ProcessesState, RowKind, Target},
};

pub struct ProcessesPanel {
    handle: Handle,
    focus: FocusHandle,
    state: ProcessesState,
}

impl ProcessesPanel {
    pub fn new(handle: Handle, cx: &mut Context<Self>) -> Self {
        Self {
            handle,
            focus: cx.focus_handle(),
            state: ProcessesState::default(),
        }
    }
}

impl ToolPanel for ProcessesPanel {
    fn set_handle(&mut self, handle: Handle) {
        self.handle = handle;
    }
}

impl BasePanel for ProcessesPanel {
    fn panel_name(&self) -> &'static str {
        PROCESSES_PANEL_NAME
    }

    fn closable(&self, _: &App) -> bool {
        true
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for ProcessesPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Processes"
    }
}

impl EventEmitter<PanelEvent> for ProcessesPanel {}

impl Focusable for ProcessesPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ProcessesPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (processes, cron_jobs, cron_runs, projects) = self.handle.read(|m| {
            (
                m.processes.clone(),
                m.cron_jobs.clone(),
                m.cron_runs.clone(),
                m.projects.clone(),
            )
        });
        let now = unix_now();
        let filter_projects = processes_panel::project_names(&processes, &cron_jobs, &projects);
        let rows = processes_panel::build_rows(
            &processes,
            &cron_jobs,
            &cron_runs,
            &projects,
            self.state.project_filter.as_deref(),
            self.state.oldest_first,
        );
        let filter_label = match &self.state.project_filter {
            Some(name) => format!("Project: {name}"),
            None => "Project: All".to_owned(),
        };
        let sort_label = if self.state.oldest_first {
            "Age: oldest"
        } else {
            "Age: newest"
        };
        let selected_count = self
            .state
            .selected
            .iter()
            .filter(|t| rows.iter().any(|r| &r.target == *t))
            .count();
        let confirm_msg = if self.state.confirming_bulk {
            processes_panel::bulk_confirm_message(&self.state.selected, &rows)
        } else {
            None
        };

        let mut toolbar = div()
            .flex_none()
            .px(px(12.0))
            .py(px(6.0))
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(6.0))
            .items_center()
            .child(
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
                    .child(filter_label)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                            this.state.cycle_project_filter(&filter_projects);
                            cx.notify();
                        }),
                    ),
            )
            .child(
                small_button(sort_label).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                        this.state.toggle_sort();
                        cx.notify();
                    }),
                ),
            )
            .child(small_button("Refresh").on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                    this.handle.refresh();
                    cx.notify();
                }),
            ));

        if selected_count > 0 && confirm_msg.is_none() {
            let label = format!("Kill selected ({selected_count})");
            toolbar = toolbar.child(
                div()
                    .flex_none()
                    .px(px(6.0))
                    .h(px(20.0))
                    .flex()
                    .items_center()
                    .text_size(px(11.0))
                    .text_color(rgb(0xffffff))
                    .bg(rgb(DANGER_COLOR))
                    .cursor_pointer()
                    .child(label)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                            this.state.confirming_bulk = true;
                            cx.notify();
                        }),
                    ),
            );
        }

        let mut panel = div()
            .size_full()
            .bg(rgb(SIDEBAR_COLOR))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(toolbar);

        if let Some(msg) = confirm_msg {
            let targets: Vec<Target> = rows
                .iter()
                .filter(|r| self.state.selected.contains(&r.target))
                .map(|r| r.target)
                .collect();
            panel = panel.child(
                div()
                    .flex_none()
                    .px(px(12.0))
                    .py(px(6.0))
                    .bg(rgb(BAR_COLOR))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(div().text_size(px(12.0)).text_color(rgb(0xffffff)).child(msg))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex_none()
                                    .px(px(6.0))
                                    .h(px(20.0))
                                    .flex()
                                    .items_center()
                                    .text_size(px(11.0))
                                    .text_color(rgb(0xffffff))
                                    .bg(rgb(DANGER_COLOR))
                                    .cursor_pointer()
                                    .child("Confirm")
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                            this.handle.kill_targets(&targets);
                                            this.state.selected.clear();
                                            this.state.confirming_bulk = false;
                                            cx.notify();
                                        }),
                                    ),
                            )
                            .child(small_button("Cancel").on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                    this.state.confirming_bulk = false;
                                    cx.notify();
                                }),
                            )),
                    ),
            );
        }

        if rows.is_empty() {
            return panel.child(
                div()
                    .px(px(12.0))
                    .py(px(12.0))
                    .text_size(px(12.0))
                    .text_color(rgb(TEXT_COLOR))
                    .child("nothing running"),
            );
        }

        let row_divs: Vec<Div> = rows
            .into_iter()
            .map(|row| {
                let target = row.target;
                let is_selected = self.state.selected.contains(&target);
                let action_label = row.action_label();
                let is_stuck = row.is_stuck();

                let (title, subtitle) = match &row.kind {
                    RowKind::Session { info } => {
                        let age = processes_panel::age_label(info.started, now);
                        let agent_tag = info
                            .agent
                            .map(|a| format!(" · {}", processes_panel::agent_label(a)))
                            .unwrap_or_default();
                        let state_tag = if is_stuck { " · STUCK" } else { "" };
                        let title = format!("{}{agent_tag}{state_tag}", info.pane_name);
                        let cmd = info
                            .foreground_cmd
                            .as_deref()
                            .map(|c| format!(" · {c}"))
                            .unwrap_or_default();
                        let subtitle = format!(
                            "pid {} · {}/{} · {}{cmd}",
                            info.pid, row.project, info.tab, age
                        );
                        (title, subtitle)
                    }
                    RowKind::CronRun { run, job_name } => {
                        let age = processes_panel::age_label(run.started, now);
                        let title = format!("{job_name} · cron run");
                        let subtitle = format!("{} · running · {age}", row.project);
                        (title, subtitle)
                    }
                    RowKind::CronJob { job } => {
                        let state = if job.enabled { "enabled" } else { "disabled" };
                        let title = format!("{} · cron job", job.name);
                        let subtitle = format!("{} · {} · {state}", row.project, job.schedule);
                        (title, subtitle)
                    }
                };

                div()
                    .flex_none()
                    .px(px(12.0))
                    .py(px(6.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .bg(rgb(if is_selected {
                        TAB_ACTIVE_COLOR
                    } else {
                        SIDEBAR_COLOR
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .overflow_hidden()
                            .child(
                                small_button(if is_selected { "[x]" } else { "[ ]" }).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                        this.state.toggle_select(target);
                                        cx.stop_propagation();
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(rgb(if is_stuck {
                                                0xef4444
                                            } else {
                                                0xffffff
                                            }))
                                            .child(title),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(rgb(TEXT_COLOR))
                                            .child(subtitle),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px(px(6.0))
                            .h(px(20.0))
                            .flex()
                            .items_center()
                            .text_size(px(11.0))
                            .text_color(rgb(0xffffff))
                            .bg(rgb(if is_stuck {
                                DANGER_COLOR
                            } else {
                                BAR_COLOR
                            }))
                            .cursor_pointer()
                            .child(action_label)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                    match target {
                                        Target::Session(id) => this.handle.kill_session(id),
                                        Target::CronRun(id) => this.handle.kill_cron_run(id),
                                        Target::CronJob(id) => this.handle.cron_delete(id),
                                    }
                                    this.state.selected.remove(&target);
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            ),
                    )
            })
            .collect();

        panel.child(
            div()
                .id("processes-list")
                .flex_1()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .children(row_divs),
        )
    }
}
