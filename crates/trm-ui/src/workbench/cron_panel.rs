//! Dockable Cron panel shared by "Cron (project)" and "Cron (global)".
//!
//! Jobs appear as collapsible disclosure cards with edit (pencil), enable/disable,
//! next-run/last-run details, and delete confirmation.

use std::{cell::Cell, collections::HashSet, rc::Rc};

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
use trm_proto::{CronJobId, CronJobInfo, CronMode, CronRunInfo, CronRunStatus, ProjectId};

use super::{
    catalogue::{CRON_GLOBAL_PANEL_NAME, CRON_PROJECT_PANEL_NAME},
    small_button, unix_now,
};
use crate::{
    BAR_COLOR, BORDER_COLOR, DANGER_COLOR, DIVIDER_COLOR, FOCUS_COLOR, FONT_FAMILY, SIDEBAR_COLOR,
    TEXT_COLOR, TEXT_PRIMARY,
    client::Handle,
    cron::{relative, run_line},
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FormField {
    Name,
    Schedule,
    Command,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct JobForm {
    editing: Option<CronJobId>,
    project: Option<ProjectId>,
    name: String,
    schedule: String,
    command: String,
    mode: CronMode,
    active_field: FormField,
    error: Option<String>,
}

impl JobForm {
    fn new_job(project: Option<ProjectId>) -> Self {
        Self {
            editing: None,
            project,
            name: String::new(),
            schedule: "every 5m".to_owned(),
            command: String::new(),
            mode: CronMode::Background,
            active_field: FormField::Name,
            error: None,
        }
    }

    fn edit_job(job: &CronJobInfo) -> Self {
        Self {
            editing: Some(job.id),
            project: job.project,
            name: job.name.clone(),
            schedule: job.schedule.clone(),
            command: job.command.clone(),
            mode: job.mode,
            active_field: FormField::Name,
            error: None,
        }
    }

    fn active_text_mut(&mut self) -> &mut String {
        match self.active_field {
            FormField::Name => &mut self.name,
            FormField::Schedule => &mut self.schedule,
            FormField::Command => &mut self.command,
        }
    }

    fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err("Name is required.".to_owned());
        }
        if self.command.trim().is_empty() {
            return Err("Command is required.".to_owned());
        }
        describe_schedule(&self.schedule, "UTC").map(|_| ())
    }
}

/// Pure human-readable schedule summary (also used for live validation preview).
pub fn describe_schedule(schedule: &str, zone: &str) -> Result<String, String> {
    let trimmed = schedule.trim();
    if let Some(rest) = trimmed.strip_prefix("every ") {
        let rest = rest.trim();
        let (num, unit) = rest
            .strip_suffix('s')
            .map(|n| (n, "second(s)"))
            .or_else(|| rest.strip_suffix('m').map(|n| (n, "minute(s)")))
            .or_else(|| rest.strip_suffix('h').map(|n| (n, "hour(s)")))
            .ok_or_else(|| "Use `every <n>s|m|h` or `daily HH:MM`.".to_owned())?;
        let val: u64 = num
            .parse()
            .map_err(|_| "Interval must be a positive integer.".to_owned())?;
        if val == 0 {
            return Err("Interval must be greater than zero.".to_owned());
        }
        return Ok(format!("Every {val} {unit}"));
    }
    if let Some(hhmm) = trimmed.strip_prefix("daily ") {
        let hhmm = hhmm.trim();
        let parts: Vec<&str> = hhmm.split(':').collect();
        if parts.len() != 2 {
            return Err("Use `daily HH:MM` (24-hour clock).".to_owned());
        }
        let h: u8 = parts[0]
            .parse()
            .map_err(|_| "Invalid hour in `daily HH:MM`.".to_owned())?;
        let m: u8 = parts[1]
            .parse()
            .map_err(|_| "Invalid minute in `daily HH:MM`.".to_owned())?;
        if h > 23 || m > 59 {
            return Err("Hour must be 00–23 and minute 00–59.".to_owned());
        }
        return Ok(format!("Daily at {h:02}:{m:02} ({zone})"));
    }
    Err("Use `every <n>s|m|h` or `daily HH:MM`.".to_owned())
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
    scope: CronScope,
    handle: Handle,
    focus: FocusHandle,
    expanded: HashSet<CronJobId>,
    form: Option<JobForm>,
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
            focus: cx.focus_handle(),
            expanded: HashSet::new(),
            form: None,
            confirm_delete: None,
            form_request,
        }
    }

    fn toggle_card(&mut self, id: CronJobId) {
        if !self.expanded.remove(&id) {
            self.expanded.insert(id);
        }
    }

    fn submit_form(&mut self) {
        let Some(form) = self.form.take() else {
            return;
        };
        if let Err(err) = form.validate() {
            let mut failed = form;
            failed.error = Some(err);
            self.form = Some(failed);
            return;
        }
        let name = form.name.trim().to_owned();
        let schedule = form.schedule.trim().to_owned();
        let command = form.command.trim().to_owned();
        let mode = if self.scope == CronScope::Global {
            CronMode::Background
        } else {
            form.mode
        };
        match form.editing {
            Some(job) => self.handle.cron_update(job, name, schedule, command, mode),
            None => self
                .handle
                .cron_create(form.project, name, schedule, command, mode),
        }
    }

    fn on_form_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let Some(form) = &mut self.form else {
            return;
        };
        let keystroke = &event.keystroke;
        match keystroke.key.as_str() {
            "escape" => {
                self.form = None;
                cx.stop_propagation();
                cx.notify();
            }
            "tab" => {
                form.active_field = match form.active_field {
                    FormField::Name => FormField::Schedule,
                    FormField::Schedule => FormField::Command,
                    FormField::Command => FormField::Name,
                };
                cx.stop_propagation();
                cx.notify();
            }
            "enter" => {
                self.submit_form();
                cx.stop_propagation();
                cx.notify();
            }
            "backspace" => {
                form.active_text_mut().pop();
                form.error = None;
                cx.stop_propagation();
                cx.notify();
            }
            _ => {
                if !(keystroke.modifiers.control || keystroke.modifiers.alt)
                    && let Some(ch) = keystroke.key_char.as_deref()
                {
                    form.active_text_mut()
                        .extend(ch.chars().filter(|c| !c.is_control()));
                    form.error = None;
                    cx.stop_propagation();
                    cx.notify();
                }
            }
        }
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
            CronScope::Project => "Cron (project)",
            CronScope::Global => "Cron (global)",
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
        let (active_project, jobs, runs, zone): (
            Option<ProjectId>,
            Vec<CronJobInfo>,
            Vec<CronRunInfo>,
            String,
        ) = self.handle.read(|m| {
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
            (
                project,
                jobs,
                m.cron_runs.clone(),
                m.timezone.clone().unwrap_or_else(|| "UTC".to_owned()),
            )
        });
        let now = unix_now();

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
                    .child(format!("Zone: {zone} · change")),
            );

        if can_create {
            toolbar = toolbar.child(small_button("+ New job").on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    this.form = Some(JobForm::new_job(target_project));
                    this.confirm_delete = None;
                    cx.notify();
                }),
            ));
        }

        let form_box = self.form.as_ref().map(|form| {
            let preview = describe_schedule(&form.schedule, &zone);
            let field_row = |label: &'static str, value: &str, field: FormField| {
                let active = form.active_field == field;
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(rgb(TEXT_COLOR))
                            .child(label),
                    )
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(3.0))
                            .bg(rgb(SIDEBAR_COLOR))
                            .border_1()
                            .border_color(rgb(if active { FOCUS_COLOR } else { BORDER_COLOR }))
                            .text_size(px(11.0))
                            .text_color(rgb(TEXT_PRIMARY))
                            .cursor_pointer()
                            .child(if value.is_empty() {
                                "…".to_owned()
                            } else {
                                value.to_owned()
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                    this.focus.focus(window, cx);
                                    if let Some(f) = &mut this.form {
                                        f.active_field = field;
                                    }
                                    cx.notify();
                                }),
                            ),
                    )
            };

            let mut box_div = div()
                .mx(px(8.0))
                .my(px(6.0))
                .p(px(10.0))
                .rounded(px(4.0))
                .bg(rgb(BAR_COLOR))
                .border_1()
                .border_color(rgb(FOCUS_COLOR))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(rgb(TEXT_PRIMARY))
                        .child(if form.editing.is_some() {
                            "Edit scheduled job"
                        } else {
                            "New scheduled job"
                        }),
                )
                .child(field_row("Name", &form.name, FormField::Name))
                .child(field_row(
                    "Schedule (every <n>s|m|h or daily HH:MM)",
                    &form.schedule,
                    FormField::Schedule,
                ))
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(rgb(match &preview {
                            Ok(_) => TEXT_COLOR,
                            Err(_) => 0xf87171,
                        }))
                        .child(match &preview {
                            Ok(desc) => format!("next: {desc}"),
                            Err(err) => err.clone(),
                        }),
                )
                .child(field_row("Command", &form.command, FormField::Command));

            if self.scope == CronScope::Project {
                let mode_label = match form.mode {
                    CronMode::Background => "Mode: Background (click to switch to Pane)",
                    CronMode::PersistentPane => "Mode: Persistent pane (click to switch to Background)",
                };
                box_div = box_div.child(small_button(mode_label).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                        if let Some(f) = &mut this.form {
                            f.mode = match f.mode {
                                CronMode::Background => CronMode::PersistentPane,
                                CronMode::PersistentPane => CronMode::Background,
                            };
                        }
                        cx.notify();
                    }),
                ));
            }

            if let Some(err) = &form.error {
                box_div = box_div.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(0xf87171))
                        .child(err.clone()),
                );
            }

            box_div.child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(6.0))
                    .child(small_button("Cancel").on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                            this.form = None;
                            cx.notify();
                        }),
                    ))
                    .child(
                        div()
                            .px(px(10.0))
                            .h(px(22.0))
                            .rounded(px(3.0))
                            .bg(rgb(FOCUS_COLOR))
                            .flex()
                            .items_center()
                            .text_size(px(11.0))
                            .text_color(rgb(0xffffff))
                            .cursor_pointer()
                            .child("Save")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                    this.submit_form();
                                    cx.notify();
                                }),
                            ),
                    ),
            )
        });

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
                        "No global jobs yet. Use + New job to add one (runs in $HOME)."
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
                                .child(format!("{state_label} · {}", job.schedule)),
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
                                        this.focus.focus(window, cx);
                                        this.form = Some(JobForm::edit_job(&job_for_edit));
                                        this.confirm_delete = None;
                                        cx.notify();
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
                        let schedule_words = describe_schedule(&job.schedule, &zone)
                            .unwrap_or_else(|_| job.schedule.clone());
                        let next_text = match (job.enabled, job.next_run) {
                            (true, Some(next)) => format!("Next run: {}", relative(now, next)),
                            _ => "Next run: paused".to_owned(),
                        };
                        let job_runs: Vec<&CronRunInfo> = runs
                            .iter()
                            .filter(|r| r.job == id)
                            .take(RUNS_SHOWN)
                            .collect();
                        let last_text = job_runs
                            .first()
                            .map(|r| format!("Last run: {}", run_line(r, now)))
                            .unwrap_or_else(|| "Last run: never".to_owned());
                        let mode_text = match job.mode {
                            CronMode::Background => "background",
                            CronMode::PersistentPane => "persistent pane",
                        };

                        let run_rows: Vec<Div> = job_runs
                            .into_iter()
                            .map(|run| {
                                let pane = run.pane;
                                let row = div()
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
                                    .child(job.command),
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
                                                        this.form = None;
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
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                this.on_form_key(event, cx);
            }))
            .size_full()
            .overflow_y_scroll()
            .bg(rgb(SIDEBAR_COLOR))
            .flex()
            .flex_col()
            .child(toolbar)
            .children(form_box)
            .children(delete_confirm)
            .children(cards)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describe_schedule_formats_intervals_and_daily_times_and_rejects_bad_input() {
        assert_eq!(
            describe_schedule("every 5m", "Europe/Madrid").unwrap_or_default(),
            "Every 5 minute(s)"
        );
        assert_eq!(
            describe_schedule("daily 09:30", "Europe/Madrid").unwrap_or_default(),
            "Daily at 09:30 (Europe/Madrid)"
        );
        assert!(describe_schedule("every 0m", "UTC").is_err());
        assert!(describe_schedule("daily 25:00", "UTC").is_err());
        assert!(describe_schedule("weekly mon", "UTC").is_err());
    }
}
