//! Dockable Processes panel for the workbench.

use gpui_kit::{
    AnyElement, App, Context, Div, EventEmitter, FocusHandle, Focusable, IntoElement, KeyDownEvent,
    Render, SharedString, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, FocusTrapElement as _, Icon, Sizable as _,
        button::ButtonVariants as _,
        checkbox::Checkbox,
        dock::{BasePanel, Panel, PanelEvent},
        scroll::ScrollableElement as _,
    },
    div,
    prelude::{FluentBuilder as _, InteractiveElement as _, ParentElement as _, Styled as _},
    px,
};

use super::{
    catalogue::PROCESSES_PANEL_NAME,
    controls::{button_row, confirm_card, icon_button, notice, panel_root, text_button},
    tool_panel::ToolPanel,
    unix_now,
};
use crate::{
    client::Handle,
    processes_panel::{self, ProcessRow, ProcessesState, RowKind, Target},
};

pub struct ProcessesPanel {
    handle: Handle,
    focus: FocusHandle,
    /// Holds Tab inside the question before ending several processes.
    question_focus: FocusHandle,
    state: ProcessesState,
}

impl ProcessesPanel {
    pub fn new(handle: Handle, cx: &mut Context<Self>) -> Self {
        Self {
            handle,
            focus: cx.focus_handle(),
            question_focus: cx.focus_handle(),
            state: ProcessesState::default(),
        }
    }
}

impl ToolPanel for ProcessesPanel {
    fn set_handle(&mut self, handle: Handle) {
        self.handle = handle;
        // Ids are per daemon: a selection kept from another one would end the wrong processes.
        self.state = ProcessesState {
            oldest_first: self.state.oldest_first,
            ..ProcessesState::default()
        };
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

/// The name of a process and what it is doing.
fn describe(row: &ProcessRow, now: u64) -> (String, String) {
    match &row.kind {
        RowKind::Session { info } => {
            let age = processes_panel::age_label(info.started, now);
            let agent = info
                .agent
                .map(|a| format!(" · {}", processes_panel::agent_label(a)))
                .unwrap_or_default();
            let stuck = if row.is_stuck() { " · STUCK" } else { "" };
            let command = info
                .foreground_cmd
                .as_deref()
                .map(|c| format!(" · {c}"))
                .unwrap_or_default();
            (
                format!("{}{agent}{stuck}", info.pane_name),
                format!(
                    "pid {} · {}/{} · {age}{command}",
                    info.pid, row.project, info.tab
                ),
            )
        }
        RowKind::CronRun { run, job_name } => {
            let age = processes_panel::age_label(run.started, now);
            (
                format!("{job_name} · cron run"),
                format!("{} · running · {age}", row.project),
            )
        }
        RowKind::CronJob { job } => {
            let state = if job.enabled { "enabled" } else { "disabled" };
            (
                format!("{} · cron job", job.name),
                format!("{} · {} · {state}", row.project, job.schedule),
            )
        }
    }
}

impl ProcessesPanel {
    fn close_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.confirming_bulk = false;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn render_toolbar(
        &self,
        projects: Vec<String>,
        selected: usize,
        asking: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let filter = match &self.state.project_filter {
            Some(name) => format!("Project: {name}"),
            None => "Project: All".to_owned(),
        };
        let (sort_icon, sort) = if self.state.oldest_first {
            (IconName::SortAscending, "Age: oldest")
        } else {
            (IconName::SortDescending, "Age: newest")
        };
        div()
            .flex_none()
            .p(px(8.0))
            .border_b_1()
            .border_color(cx.theme().border)
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(4.0))
            .child(
                text_button("processes-filter", filter)
                    .max_w_full()
                    .tooltip("Show the next project")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.cycle_project_filter(&projects);
                        cx.notify();
                    })),
            )
            .child(
                text_button("processes-sort", sort)
                    .icon(Icon::new(sort_icon))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.toggle_sort();
                        cx.notify();
                    })),
            )
            .child(
                icon_button("processes-refresh", IconName::RefreshCw, "Refresh").on_click(
                    cx.listener(|this, _, _, cx| {
                        this.handle.refresh();
                        cx.notify();
                    }),
                ),
            )
            .when(selected > 0 && !asking, |this| {
                this.child(
                    text_button(
                        "processes-kill-selected",
                        format!("Kill selected ({selected})…"),
                    )
                    .danger()
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.state.confirming_bulk = true;
                        this.question_focus.focus(window, cx);
                        cx.notify();
                    })),
                )
            })
    }

    fn render_question(
        &self,
        question: String,
        targets: Vec<Target>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let count = targets.len();
        confirm_card(question, "This cannot be undone.", cx)
            .child(
                button_row()
                    .child(text_button("processes-cancel", "Cancel").on_click(
                        cx.listener(|this, _, window, cx| this.close_question(window, cx)),
                    ))
                    .child(
                        text_button("processes-confirm", format!("End {count} selected"))
                            .danger()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.handle.kill_targets(&targets);
                                this.state.selected.clear();
                                this.close_question(window, cx);
                            })),
                    ),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    this.close_question(window, cx);
                    cx.stop_propagation();
                }
            }))
            .focus_trap("processes-question", &self.question_focus)
            .into_any_element()
    }

    fn render_row(&self, row: &ProcessRow, now: u64, cx: &mut Context<Self>) -> Div {
        let target = row.target;
        let selected = self.state.selected.contains(&target);
        let stuck = row.is_stuck();
        let (title, details) = describe(row, now);
        let key = match target {
            Target::Session(id) => format!("session-{}", id.0),
            Target::CronRun(id) => format!("run-{}", id.0),
            Target::CronJob(id) => format!("job-{}", id.0),
        };
        let theme = cx.theme();
        let action = text_button(
            SharedString::from(format!("process-end-{key}")),
            row.action_label(),
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            match target {
                Target::Session(id) => this.handle.kill_session(id),
                Target::CronRun(id) => this.handle.kill_cron_run(id),
                Target::CronJob(id) => this.handle.cron_delete(id),
            }
            this.state.selected.remove(&target);
            cx.notify();
        }));
        div()
            .flex_none()
            .px(px(8.0))
            .py(px(4.0))
            .rounded(theme.radius)
            .flex()
            .items_center()
            .gap(px(8.0))
            .when(selected, |this| this.bg(theme.secondary_active))
            .child(
                Checkbox::new(SharedString::from(format!("process-select-{key}")))
                    .accessibility_label(format!("Select {title}"))
                    .small()
                    .checked(selected)
                    .on_change(cx.listener(move |this, _: &bool, _, cx| {
                        this.state.toggle_select(target);
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .text_xs()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .when(stuck, |this| {
                                this.text_color(theme.danger)
                                    .child(Icon::new(IconName::TriangleAlert).xsmall())
                            })
                            .child(div().flex_1().min_w(px(0.0)).truncate().child(title)),
                    )
                    .child(div().text_color(theme.muted_foreground).child(details)),
            )
            .child(if stuck { action.danger() } else { action })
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
        let targets: Vec<Target> = rows
            .iter()
            .map(|r| r.target)
            .filter(|t| self.state.selected.contains(t))
            .collect();
        let question = self
            .state
            .confirming_bulk
            .then(|| processes_panel::bulk_confirm_message(&self.state.selected, &rows))
            .flatten();
        let toolbar = self.render_toolbar(filter_projects, targets.len(), question.is_some(), cx);
        let question = question.map(|text| self.render_question(text, targets, cx));
        let list: Vec<Div> = rows
            .iter()
            .map(|row| self.render_row(row, now, cx))
            .collect();

        panel_root("processes-panel", &self.focus, cx)
            .child(toolbar)
            .children(question)
            .when(list.is_empty(), |this| {
                this.child(notice("Nothing running.", cx))
            })
            .child(
                div().flex_1().min_h(px(0.0)).child(
                    div()
                        .size_full()
                        .p(px(4.0))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .children(list)
                        .overflow_y_scrollbar(),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use trm_proto::{ClientMessage, ProcessInfo, ProcessState, ServerMessage, SessionId};

    use super::*;
    use crate::{
        client::TestDaemon,
        workbench::controls::test_support::{assert_fit, click, is_shown, open_narrow},
    };

    #[gpui_kit::test]
    fn several_processes_end_only_after_confirming(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let process = |id: u64| ProcessInfo {
            session: SessionId(id),
            pid: 4242,
            project: "a-project-with-a-long-name".to_owned(),
            tab: "main".to_owned(),
            pane_name: format!("a-pane-with-a-very-long-name-{id}"),
            started: 0,
            agent: None,
            foreground_cmd: Some("cargo build --workspace".to_owned()),
            subscribers: 1,
            state: ProcessState::Closing,
        };
        daemon.answer(ServerMessage::Processes {
            processes: vec![process(1), process(2)],
        });
        let handle = daemon.handle();
        let (_, cx) = open_narrow(&daemon, cx, |_, cx| ProcessesPanel::new(handle, cx));

        click(cx, "process-select-session-1");
        assert!(is_shown(cx, "processes-kill-selected"));
        click(cx, "processes-kill-selected");
        assert_fit(
            cx,
            [
                "processes-filter".into(),
                "processes-sort".into(),
                "processes-refresh".into(),
                "process-end-session-2".into(),
                "processes-cancel".into(),
                "processes-confirm".into(),
            ],
        );
        cx.simulate_keystrokes("enter escape");
        assert!(!is_shown(cx, "processes-confirm"));
        assert_eq!(daemon.next_request(), None);

        click(cx, "processes-kill-selected");
        click(cx, "processes-confirm");
        assert_eq!(
            daemon.next_request(),
            Some(ClientMessage::KillSession {
                session: SessionId(1)
            })
        );
        // The lists are asked for again, but the other process goes on.
        while let Some(request) = daemon.next_request() {
            assert!(!matches!(request, ClientMessage::KillSession { .. }));
        }
    }
}
