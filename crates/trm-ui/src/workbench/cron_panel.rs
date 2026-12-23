//! Dockable Cron panel shared by "Cron (project)" and "Cron (global)".
//!
//! Jobs appear as collapsible disclosure cards with edit (pencil), enable/disable,
//! next-run/last-run details, and delete confirmation.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

use gpui_kit::{
    App, Context, Div, EventEmitter, FocusHandle, Focusable, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, Render, Window,
    component::dock::{BasePanel, Panel, PanelEvent},
    div,
    prelude::{
        InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _, Styled as _,
    },
    px, rgb,
};
use trm_proto::{
    CronArtifactInfo, CronJobId, CronJobInfo, CronMode, CronRunId, CronRunInfo, CronRunStatus,
    MAX_FS_READ, ProjectId,
};

use super::{
    catalogue::{CRON_GLOBAL_PANEL_NAME, CRON_PROJECT_PANEL_NAME},
    cron_form::{self, JobForm},
    small_button,
    tool_panel::ToolPanel,
};
use crate::{
    BAR_COLOR, BORDER_COLOR, DANGER_COLOR, DIVIDER_COLOR, FOCUS_COLOR, FONT_FAMILY, SIDEBAR_COLOR,
    TEXT_COLOR, TEXT_PRIMARY,
    client::Handle,
    cron::{format_datetime, run_line},
    schedule::describe_text,
};

const RUNS_SHOWN: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CronScope {
    Project,
    Global,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CronFormRequest {
    SetTimezone,
}

fn option_chip(label: impl Into<String>, selected: bool) -> Div {
    div()
        .flex_none()
        .px(px(6.0))
        .py(px(2.0))
        .rounded(px(3.0))
        .border_1()
        .border_color(rgb(if selected { FOCUS_COLOR } else { BORDER_COLOR }))
        .bg(rgb(if selected { FOCUS_COLOR } else { SIDEBAR_COLOR }))
        .text_size(px(10.0))
        .text_color(rgb(if selected { 0xffffff } else { TEXT_COLOR }))
        .hover(|d| {
            if selected {
                d
            } else {
                d.bg(rgb(DIVIDER_COLOR)).text_color(rgb(TEXT_PRIMARY))
            }
        })
        .cursor_pointer()
        .child(label.into())
}

fn run_color(status: CronRunStatus) -> u32 {
    match status {
        CronRunStatus::Running => 0x3b82f6,
        CronRunStatus::Succeeded => 0x22c55e,
        CronRunStatus::Failed => 0xef4444,
        CronRunStatus::Skipped => 0x888888,
    }
}

struct CronSnapshot {
    active_project: Option<ProjectId>,
    jobs: Vec<CronJobInfo>,
    runs: Vec<CronRunInfo>,
    artifacts: HashMap<CronRunId, Vec<CronArtifactInfo>>,
    logs: HashMap<CronRunId, (String, u64)>,
    zone: String,
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

pub struct CronPanel {
    scope: CronScope,
    handle: Handle,
    daemon_name: Option<String>,
    focus: FocusHandle,
    expanded: HashSet<CronJobId>,
    expanded_runs: HashSet<CronRunId>,
    full_log_runs: HashSet<CronRunId>,
    confirm_delete: Option<(CronJobId, String)>,
    form_request: Rc<Cell<Option<CronFormRequest>>>,
}

impl CronPanel {
    pub fn new(
        scope: CronScope,
        handle: Handle,
        form_request: Rc<Cell<Option<CronFormRequest>>>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            scope,
            handle,
            daemon_name: None,
            focus: cx.focus_handle(),
            expanded: HashSet::new(),
            expanded_runs: HashSet::new(),
            full_log_runs: HashSet::new(),
            confirm_delete: None,
            form_request,
        }
    }

    pub fn set_daemon_name(&mut self, name: Option<String>) {
        self.daemon_name = name;
    }

    /// Opens a floating form for a new job. A global panel ignores `project`.
    pub fn open_new_job_form(
        &mut self,
        project: Option<ProjectId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = match self.scope {
            CronScope::Global => None,
            CronScope::Project => project,
        };
        self.open_form(JobForm::new_job(target), window, cx);
    }

    fn open_form(&mut self, job: JobForm, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_delete = None;
        cron_form::open(
            self.scope,
            self.handle.clone(),
            job,
            &cx.entity(),
            window,
            cx,
        );
        cx.notify();
    }

    fn toggle_card(&mut self, id: CronJobId) {
        if !self.expanded.remove(&id) {
            self.expanded.insert(id);
        }
    }

    fn toggle_run(&mut self, id: CronRunId, has_dir: bool) {
        if !self.expanded_runs.remove(&id) {
            self.expanded_runs.insert(id);
            if has_dir {
                self.handle.cron_list_artifacts(id);
            }
        }
    }
}

impl ToolPanel for CronPanel {
    fn set_handle(&mut self, handle: Handle) {
        self.handle = handle;
        self.confirm_delete = None;
        self.expanded.clear();
        self.expanded_runs.clear();
        self.full_log_runs.clear();
    }
}

impl BasePanel for CronPanel {
    fn panel_name(&self) -> &'static str {
        match self.scope {
            CronScope::Project => CRON_PROJECT_PANEL_NAME,
            CronScope::Global => CRON_GLOBAL_PANEL_NAME,
        }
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
        match self.scope {
            CronScope::Project => "Cron (project)".to_owned(),
            CronScope::Global => match self.daemon_name.as_deref() {
                Some(name) if !name.is_empty() => format!("Cron ({name})"),
                _ => "Cron (global)".to_owned(),
            },
        }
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
        let snap = {
            self.handle.read(|m| {
                let project = m.active_project();
                let jobs = m
                    .cron_jobs
                    .iter()
                    .filter(|j| match self.scope {
                        CronScope::Project => project.is_some() && j.project == project,
                        CronScope::Global => j.project.is_none(),
                    })
                    .cloned()
                    .collect();
                CronSnapshot {
                    active_project: project,
                    jobs,
                    runs: m.cron_runs.clone(),
                    artifacts: m.cron_artifacts.clone(),
                    logs: m.cron_logs.clone(),
                    zone: m.timezone.clone().unwrap_or_else(|| "UTC".to_owned()),
                }
            })
        };
        let CronSnapshot {
            active_project,
            jobs,
            runs,
            artifacts: artifacts_map,
            logs: logs_map,
            zone,
        } = snap;

        let can_create = self.scope == CronScope::Global || active_project.is_some();
        let target_project = match self.scope {
            CronScope::Project => active_project,
            CronScope::Global => None,
        };

        let mut toolbar = div()
            .flex_none()
            .px(px(12.0))
            .py(px(6.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .border_b_1()
            .border_color(rgb(BORDER_COLOR))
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
                    .child(zone.clone()),
            );

        if can_create {
            toolbar = toolbar.child(small_button("+").on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    this.open_new_job_form(target_project, window, cx);
                }),
            ));
        }

        let delete_confirm = self.confirm_delete.as_ref().map(|(id, name)| {
            let id = *id;
            div()
                .mx(px(8.0))
                .my(px(6.0))
                .p(px(10.0))
                .rounded(px(4.0))
                .bg(rgb(BAR_COLOR))
                .border_1()
                .border_color(rgb(DANGER_COLOR))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(rgb(TEXT_PRIMARY))
                        .child(format!("Delete scheduled job “{name}”?")),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_end()
                        .gap(px(6.0))
                        .child(small_button("Cancel").on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                this.confirm_delete = None;
                                cx.notify();
                            }),
                        ))
                        .child(
                            div()
                                .px(px(8.0))
                                .h(px(22.0))
                                .rounded(px(3.0))
                                .bg(rgb(DANGER_COLOR))
                                .flex()
                                .items_center()
                                .text_size(px(11.0))
                                .text_color(rgb(0xffffff))
                                .cursor_pointer()
                                .child("Delete job")
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                        this.handle.cron_delete(id);
                                        this.confirm_delete = None;
                                        cx.notify();
                                    }),
                                ),
                        ),
                )
        });

        let cards: Vec<Div> = if self.scope == CronScope::Project && active_project.is_none() {
            vec![
                div()
                    .px(px(12.0))
                    .py(px(16.0))
                    .text_size(px(12.0))
                    .text_color(rgb(TEXT_COLOR))
                    .child("Select a project to view its scheduled jobs."),
            ]
        } else if jobs.is_empty() {
            vec![
                div()
                    .px(px(12.0))
                    .py(px(16.0))
                    .text_size(px(12.0))
                    .text_color(rgb(TEXT_COLOR))
                    .child(if self.scope == CronScope::Global {
                        "No global jobs yet. Use + to add one (runs in $HOME)."
                    } else {
                        "No jobs in this project yet."
                    }),
            ]
        } else {
            jobs.into_iter()
                .map(|job| {
                    let id = job.id;
                    let is_expanded = self.expanded.contains(&id);
                    let chevron = if is_expanded { "▾" } else { "▸" };
                    let state_label = if job.enabled { "Enabled" } else { "Disabled" };
                    let state_color = if job.enabled { 0x22c55e } else { 0x888888 };

                    let chevron_btn = div()
                        .id(("cron-chevron", id.0))
                        .flex_none()
                        .size(px(22.0))
                        .rounded(px(4.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .text_color(rgb(TEXT_PRIMARY))
                        .hover(|d| d.bg(rgb(DIVIDER_COLOR)))
                        .focus(|d| d.border_1().border_color(rgb(FOCUS_COLOR)))
                        .cursor_pointer()
                        .child(chevron)
                        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _window, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                cx.stop_propagation();
                                this.toggle_card(id);
                                cx.notify();
                            }
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                cx.stop_propagation();
                                this.toggle_card(id);
                                cx.notify();
                            }),
                        );

                    let job_for_edit = job.clone();
                    let name_for_del = job.name.clone();
                    let header = div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(chevron_btn)
                        .child(
                            div()
                                .flex_none()
                                .size(px(8.0))
                                .rounded_full()
                                .bg(rgb(state_color)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(12.0))
                                .text_color(rgb(TEXT_PRIMARY))
                                .child(job.name.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(10.0))
                                .text_color(rgb(TEXT_COLOR))
                                .child(format!(
                                    "{state_label} · {}",
                                    describe_text(&job.schedule)
                                )),
                        )
                        .child(
                            div()
                                .id(("cron-run-now", id.0))
                                .flex_none()
                                .px(px(5.0))
                                .h(px(20.0))
                                .rounded(px(3.0))
                                .flex()
                                .items_center()
                                .text_size(px(10.0))
                                .text_color(rgb(TEXT_COLOR))
                                .hover(|d| d.bg(rgb(DIVIDER_COLOR)).text_color(rgb(TEXT_PRIMARY)))
                                .cursor_pointer()
                                .child("▶")
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                        cx.stop_propagation();
                                        this.handle.cron_run_now(id);
                                        this.expanded.insert(id);
                                        cx.notify();
                                    }),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .px(px(5.0))
                                .h(px(20.0))
                                .rounded(px(3.0))
                                .flex()
                                .items_center()
                                .text_size(px(11.0))
                                .text_color(rgb(TEXT_COLOR))
                                .hover(|d| d.bg(rgb(DIVIDER_COLOR)).text_color(rgb(TEXT_PRIMARY)))
                                .cursor_pointer()
                                .child("✎")
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        this.open_form(
                                            JobForm::edit_job(&job_for_edit),
                                            window,
                                            cx,
                                        );
                                    }),
                                ),
                        );

                    let mut card = div()
                        .flex_none()
                        .mx(px(8.0))
                        .my(px(4.0))
                        .p(px(8.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(rgb(BORDER_COLOR))
                        .bg(rgb(BAR_COLOR))
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(header);

                    if is_expanded {
                        let schedule_words = describe_text(&job.schedule);
                        let next_text = match (job.enabled, job.next_run) {
                            (true, Some(next)) => {
                                format!("Next run: {}", format_datetime(next, &zone))
                            }
                            _ => "Next run: paused".to_owned(),
                        };
                        let job_runs: Vec<&CronRunInfo> = runs
                            .iter()
                            .filter(|r| r.job == id)
                            .take(RUNS_SHOWN)
                            .collect();
                        let last_text = job_runs
                            .first()
                            .map(|r| format!("Last run: {}", run_line(r, &zone)))
                            .unwrap_or_else(|| "Last run: never".to_owned());
                        let mode_text = match job.mode {
                            CronMode::Background => "background",
                            CronMode::PersistentPane => "persistent pane",
                        };

                        let run_rows: Vec<Div> = job_runs
                            .into_iter()
                            .map(|run| {
                                let run_id = run.id;
                                let pane = run.pane;
                                let has_dir = run.run_dir.is_some();
                                let is_running = run.status == CronRunStatus::Running;
                                let has_details = pane.is_none()
                                    && (has_dir
                                        || is_running
                                        || !run.summary.trim().is_empty());
                                let is_run_expanded =
                                    has_details && self.expanded_runs.contains(&run_id);
                                let show_full_log =
                                    is_run_expanded && self.full_log_runs.contains(&run_id);
                                let mut label = run_line(run, &zone);
                                if run.artifact_count > 0 {
                                    let noun = if run.artifact_count == 1 {
                                        "file"
                                    } else {
                                        "files"
                                    };
                                    label.push_str(&format!(" · {} {noun}", run.artifact_count));
                                }
                                let mut row = div()
                                    .flex_none()
                                    .py(px(2.0))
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
                                    .child(div().flex_1().min_w(px(0.0)).overflow_hidden().child(label));
                                if is_running && pane.is_none() {
                                    row = row.child(
                                        div()
                                            .id(("cron-stop-run", run_id.0))
                                            .flex_none()
                                            .px(px(6.0))
                                            .h(px(18.0))
                                            .rounded(px(3.0))
                                            .bg(rgb(DANGER_COLOR))
                                            .flex()
                                            .items_center()
                                            .text_size(px(10.0))
                                            .text_color(rgb(0xffffff))
                                            .cursor_pointer()
                                            .child("Stop")
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(
                                                    move |this, _: &MouseDownEvent, _window, cx| {
                                                        cx.stop_propagation();
                                                        this.handle.kill_cron_run(run_id);
                                                        cx.notify();
                                                    },
                                                ),
                                            ),
                                    );
                                }
                                let header_row = match pane {
                                    Some(pane) => row.cursor_pointer().on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                            this.handle.show_pane(pane);
                                            cx.notify();
                                        }),
                                    ),
                                    None if has_details => row
                                        .hover(|d| d.text_color(rgb(TEXT_PRIMARY)))
                                        .cursor_pointer()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(
                                                move |this, _: &MouseDownEvent, _window, cx| {
                                                    cx.stop_propagation();
                                                    this.toggle_run(run_id, has_dir);
                                                    cx.notify();
                                                },
                                            ),
                                        ),
                                    None => row,
                                };
                                let mut wrapper = div().flex_none().flex().flex_col().child(header_row);
                                if is_run_expanded {
                                    let mut details = div()
                                        .mt(px(2.0))
                                        .mb(px(4.0))
                                        .p(px(6.0))
                                        .rounded(px(3.0))
                                        .bg(rgb(SIDEBAR_COLOR))
                                        .border_1()
                                        .border_color(rgb(BORDER_COLOR))
                                        .flex()
                                        .flex_col()
                                        .gap(px(6.0));

                                    if has_dir {
                                        let mut actions = div()
                                            .flex()
                                            .flex_row()
                                            .flex_wrap()
                                            .gap(px(4.0))
                                            .child(
                                                option_chip(
                                                    if show_full_log {
                                                        "Hide full log"
                                                    } else {
                                                        "Full log"
                                                    },
                                                    show_full_log,
                                                )
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(
                                                        move |this, _: &MouseDownEvent, _window, cx| {
                                                            cx.stop_propagation();
                                                            if !this.full_log_runs.remove(&run_id) {
                                                                this.full_log_runs.insert(run_id);
                                                                this.handle.cron_read_log(
                                                                    run_id,
                                                                    0,
                                                                    MAX_FS_READ,
                                                                );
                                                            }
                                                            cx.notify();
                                                        },
                                                    ),
                                                ),
                                            );
                                        if show_full_log {
                                            actions = actions.child(
                                                option_chip("Refresh log", false).on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(
                                                        move |this, _: &MouseDownEvent, _window, cx| {
                                                            cx.stop_propagation();
                                                            this.handle.cron_read_log(
                                                                run_id,
                                                                0,
                                                                MAX_FS_READ,
                                                            );
                                                            cx.notify();
                                                        },
                                                    ),
                                                ),
                                            );
                                        }
                                        actions = actions.child(
                                            option_chip("Open folder", false).on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(
                                                    move |this, _: &MouseDownEvent, _window, cx| {
                                                        cx.stop_propagation();
                                                        this.handle
                                                            .cron_open_artifact(run_id, String::new());
                                                        cx.notify();
                                                    },
                                                ),
                                            ),
                                        );
                                        details = details.child(actions);
                                    }

                                    if show_full_log {
                                        let log_text = match logs_map.get(&run_id) {
                                            Some((content, total_size)) => {
                                                if content.is_empty() {
                                                    format!("(empty log, {})", format_bytes(*total_size))
                                                } else if *total_size > content.len() as u64 {
                                                    format!(
                                                        "{content}\n… (showing {} of {})",
                                                        format_bytes(content.len() as u64),
                                                        format_bytes(*total_size)
                                                    )
                                                } else {
                                                    content.clone()
                                                }
                                            }
                                            None => "Loading output.log…".to_owned(),
                                        };
                                        details = details.child(
                                            div()
                                                .font_family(FONT_FAMILY)
                                                .text_size(px(10.0))
                                                .text_color(rgb(0xcccccc))
                                                .child(log_text),
                                        );
                                    } else if !run.summary.trim().is_empty() {
                                        details = details.child(
                                            div()
                                                .font_family(FONT_FAMILY)
                                                .text_size(px(10.0))
                                                .text_color(rgb(0xcccccc))
                                                .child(run.summary.clone()),
                                        );
                                    }

                                    if let Some(artifacts) =
                                        artifacts_map.get(&run_id).filter(|list| !list.is_empty())
                                    {
                                        let mut list_div = div()
                                            .flex()
                                            .flex_col()
                                            .gap(px(3.0))
                                            .pt(px(4.0))
                                            .border_t_1()
                                            .border_color(rgb(BORDER_COLOR))
                                            .child(
                                                div()
                                                    .text_size(px(10.0))
                                                    .text_color(rgb(TEXT_COLOR))
                                                    .child("Artifacts"),
                                            );
                                        for art in artifacts {
                                            let path = art.path.clone();
                                            let open_path = art.path.clone();
                                            let size_text = format_bytes(art.size);
                                            list_div = list_div.child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap(px(6.0))
                                                    .text_size(px(10.0))
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w(px(0.0))
                                                            .overflow_hidden()
                                                            .font_family(FONT_FAMILY)
                                                            .text_color(rgb(TEXT_PRIMARY))
                                                            .child(format!("{path} · {size_text}")),
                                                    )
                                                    .child(
                                                        option_chip("Open", false).on_mouse_down(
                                                            MouseButton::Left,
                                                            cx.listener(
                                                                move |this, _: &MouseDownEvent, _window, cx| {
                                                                    cx.stop_propagation();
                                                                    this.handle.cron_open_artifact(
                                                                        run_id,
                                                                        open_path.clone(),
                                                                    );
                                                                    cx.notify();
                                                                },
                                                            ),
                                                        ),
                                                    ),
                                            );
                                        }
                                        details = details.child(list_div);
                                    }

                                    wrapper = wrapper.child(details);
                                }
                                wrapper
                            })
                            .collect();

                        card = card
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(TEXT_COLOR))
                                    .child(format!("{schedule_words} · {mode_text}")),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(TEXT_COLOR))
                                    .child(next_text),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(TEXT_COLOR))
                                    .child(last_text),
                            )
                            .child(
                                div()
                                    .p(px(6.0))
                                    .rounded(px(3.0))
                                    .bg(rgb(SIDEBAR_COLOR))
                                    .font_family(FONT_FAMILY)
                                    .text_size(px(11.0))
                                    .text_color(rgb(0xcccccc))
                                    .child(job.command.to_shell_line(job.mode)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .justify_end()
                                    .gap(px(6.0))
                                    .child(
                                        small_button(if job.enabled { "Disable" } else { "Enable" })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(
                                                    move |this, _: &MouseDownEvent, _window, cx| {
                                                        this.handle.cron_toggle(id);
                                                        cx.notify();
                                                    },
                                                ),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .h(px(20.0))
                                            .flex()
                                            .items_center()
                                            .text_size(px(11.0))
                                            .text_color(rgb(0xffffff))
                                            .bg(rgb(DANGER_COLOR))
                                            .cursor_pointer()
                                            .child("Delete")
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(
                                                    move |this, _: &MouseDownEvent, _window, cx| {
                                                        this.confirm_delete =
                                                            Some((id, name_for_del.clone()));
                                                        cx.notify();
                                                    },
                                                ),
                                            ),
                                    ),
                            )
                            .children(run_rows);
                    }
                    card
                })
                .collect()
        };

        div()
            .id(match self.scope {
                CronScope::Project => "cron-project-panel",
                CronScope::Global => "cron-global-panel",
            })
            .track_focus(&self.focus)
            .size_full()
            .overflow_y_scroll()
            .bg(rgb(SIDEBAR_COLOR))
            .flex()
            .flex_col()
            .child(toolbar)
            .children(delete_confirm)
            .children(cards)
    }
}
