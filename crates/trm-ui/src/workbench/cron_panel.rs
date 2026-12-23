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
    AnyElement, App, Context, Div, EventEmitter, FocusHandle, Focusable, IntoElement, KeyDownEvent,
    Render, SharedString, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, FocusTrapElement as _, Icon, Selectable as _,
        Sizable as _,
        button::ButtonVariants as _,
        dock::{BasePanel, Panel, PanelEvent},
        scroll::ScrollableElement as _,
    },
    div,
    prelude::{FluentBuilder as _, InteractiveElement as _, ParentElement as _, Styled as _},
    px,
};
use trm_proto::{
    CronArtifactInfo, CronJobId, CronJobInfo, CronMode, CronRunId, CronRunInfo, CronRunStatus,
    MAX_FS_READ, ProjectId,
};

use super::{
    catalogue::{CRON_GLOBAL_PANEL_NAME, CRON_PROJECT_PANEL_NAME},
    controls::{
        self, button_row, confirm_card, disclosure_icon, icon_button, keep_control_keys,
        row_button, text_button,
    },
    cron_form::{self, JobForm},
    tool_panel::ToolPanel,
};
use crate::{
    FONT_FAMILY,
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

/// The result of a run, by shape and color. `run_line` has it in words.
fn run_icon(status: CronRunStatus, cx: &App) -> Icon {
    let theme = cx.theme();
    let (icon, color) = match status {
        CronRunStatus::Running => (IconName::CircleDot, theme.primary),
        CronRunStatus::Succeeded => (IconName::CircleCheck, theme.success),
        CronRunStatus::Failed => (IconName::CircleX, theme.danger),
        CronRunStatus::Skipped => (IconName::Minus, theme.muted_foreground),
    };
    Icon::new(icon).xsmall().text_color(color)
}

/// Commands and their output.
fn code_block(text: impl Into<SharedString>, cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .p(px(8.0))
        .rounded(theme.radius)
        .bg(theme.background)
        .font_family(FONT_FAMILY)
        .text_xs()
        .text_color(theme.foreground)
        .child(text.into())
}

/// What the log of a run says, or why there is nothing yet.
fn log_text(log: Option<&(String, u64)>) -> String {
    match log {
        Some((content, size)) if content.is_empty() => {
            format!("(empty log, {})", format_bytes(*size))
        }
        Some((content, size)) if *size > content.len() as u64 => format!(
            "{content}\n… (showing {} of {})",
            format_bytes(content.len() as u64),
            format_bytes(*size)
        ),
        Some((content, _)) => content.clone(),
        None => "Loading output.log…".to_owned(),
    }
}

/// The job the user is asked to delete.
struct ConfirmDelete {
    job: CronJobId,
    name: String,
    /// Holds Tab inside the question, so that it cannot wander into the terminal.
    focus: FocusHandle,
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
    /// Jobs whose whole command is shown; it may be a very long prompt.
    expanded_commands: HashSet<CronJobId>,
    expanded_runs: HashSet<CronRunId>,
    full_log_runs: HashSet<CronRunId>,
    confirm_delete: Option<ConfirmDelete>,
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
            expanded_commands: HashSet::new(),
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

    fn toggle_command(&mut self, id: CronJobId) {
        if !self.expanded_commands.remove(&id) {
            self.expanded_commands.insert(id);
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
        self.expanded_commands.clear();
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

impl CronPanel {
    fn ask_to_delete(
        &mut self,
        job: CronJobId,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        self.confirm_delete = Some(ConfirmDelete { job, name, focus });
        cx.notify();
    }

    fn close_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_delete = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm_delete.is_some() && event.keystroke.key == "escape" {
            self.close_question(window, cx);
            cx.stop_propagation();
            return;
        }
        keep_control_keys(&self.focus, window, cx);
    }

    fn render_toolbar(&self, snap: &CronSnapshot, cx: &mut Context<Self>) -> Div {
        let target = match self.scope {
            CronScope::Project => snap.active_project,
            CronScope::Global => None,
        };
        let can_create = self.scope == CronScope::Global || target.is_some();
        div()
            .flex_none()
            .px(px(8.0))
            .py(px(4.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                text_button("cron-timezone", snap.zone.clone())
                    .ghost()
                    .tooltip("Change the time zone of the schedules")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.form_request.set(Some(CronFormRequest::SetTimezone));
                        cx.notify();
                    })),
            )
            .child(
                icon_button("cron-new", IconName::Plus, "New scheduled job")
                    .disabled(!can_create)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_new_job_form(target, window, cx);
                    })),
            )
    }

    fn render_question(&self, confirm: &ConfirmDelete, cx: &mut Context<Self>) -> AnyElement {
        let job = confirm.job;
        confirm_card(
            format!("Delete scheduled job “{}”?", confirm.name),
            "Its schedule and the list of its runs are deleted.",
            cx,
        )
        .child(
            button_row()
                .child(
                    text_button("cron-delete-cancel", "Cancel").on_click(
                        cx.listener(|this, _, window, cx| this.close_question(window, cx)),
                    ),
                )
                .child(
                    text_button("cron-delete-confirm", "Delete job")
                        .danger()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.handle.cron_delete(job);
                            this.close_question(window, cx);
                        })),
                ),
        )
        .focus_trap("cron-question", &confirm.focus)
        .into_any_element()
    }

    /// What there is instead of jobs, if there are none to show.
    fn notice(&self, snap: &CronSnapshot) -> Option<&'static str> {
        if self.scope == CronScope::Project && snap.active_project.is_none() {
            return Some("Select a project to view its scheduled jobs.");
        }
        snap.jobs.is_empty().then_some(match self.scope {
            CronScope::Global => "No global jobs yet. Use + to add one (runs in $HOME).",
            CronScope::Project => "No jobs in this project yet. Use + to add one.",
        })
    }

    fn render_job(&self, job: &CronJobInfo, snap: &CronSnapshot, cx: &mut Context<Self>) -> Div {
        let id = job.id;
        let expanded = self.expanded.contains(&id);
        let theme = cx.theme();
        let (state_icon, state_color, state) = if job.enabled {
            (IconName::CircleCheck, theme.success, "Enabled")
        } else {
            (IconName::Pause, theme.muted_foreground, "Disabled")
        };
        let summary = format!("{state} · {}", describe_text(&job.schedule));
        let edited = job.clone();
        let header = div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(
                row_button(("cron-job", id.0))
                    .h_auto()
                    .py(px(4.0))
                    .aria_expanded(expanded)
                    .accessibility_label(format!("{}, {summary}", job.name))
                    .tooltip(format!("{}\n{summary}", job.name))
                    .child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        disclosure_icon(expanded)
                                            .text_color(theme.muted_foreground),
                                    )
                                    .child(Icon::new(state_icon).xsmall().text_color(state_color))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .truncate()
                                            .text_color(theme.foreground)
                                            .child(job.name.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .truncate()
                                    .text_color(theme.muted_foreground)
                                    .child(summary),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_card(id);
                        cx.notify();
                    })),
            )
            .child(
                icon_button(("cron-run-now", id.0), IconName::Play, "Run now").on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.handle.cron_run_now(id);
                        this.expanded.insert(id);
                        cx.notify();
                    }),
                ),
            )
            .child(
                icon_button(("cron-edit", id.0), IconName::Pencil, "Edit job").on_click(
                    cx.listener(move |this, _, window, cx| {
                        this.open_form(JobForm::edit_job(&edited), window, cx);
                    }),
                ),
            );
        div()
            .flex_none()
            .mx(px(8.0))
            .p(px(4.0))
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary)
            .child(header)
            .when(expanded, |card| {
                card.child(self.render_job_details(job, snap, cx))
            })
    }

    fn render_job_details(
        &self,
        job: &CronJobInfo,
        snap: &CronSnapshot,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = job.id;
        let zone = &snap.zone;
        let next = match (job.enabled, job.next_run) {
            (true, Some(next)) => format!("Next run: {}", format_datetime(next, zone)),
            _ => "Next run: paused".to_owned(),
        };
        let runs: Vec<&CronRunInfo> = snap
            .runs
            .iter()
            .filter(|r| r.job == id)
            .take(RUNS_SHOWN)
            .collect();
        let last = runs.first().map_or_else(
            || "Last run: never".to_owned(),
            |r| format!("Last run: {}", run_line(r, zone)),
        );
        let mode = match job.mode {
            CronMode::Background => "background",
            CronMode::PersistentPane => "persistent pane",
        };
        let name = job.name.clone();
        let (toggle_icon, toggle) = if job.enabled {
            (IconName::Pause, "Disable")
        } else {
            (IconName::Play, "Enable")
        };
        div()
            .p(px(4.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(format!("{} · {mode}", describe_text(&job.schedule)))
                    .child(next)
                    .child(last),
            )
            .child(self.render_command(job, cx))
            .child(
                button_row()
                    .child(
                        text_button(("cron-toggle", id.0), toggle)
                            .icon(Icon::new(toggle_icon))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.handle.cron_toggle(id);
                                cx.notify();
                            })),
                    )
                    .child(
                        text_button(("cron-delete", id.0), "Delete…")
                            .icon(Icon::new(IconName::Trash))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.ask_to_delete(id, name.clone(), window, cx);
                            })),
                    ),
            )
            .children(
                runs.into_iter()
                    .map(|run| self.render_run(run, snap, cx))
                    .collect::<Vec<_>>(),
            )
    }

    /// What the job runs: its first line, and the rest on demand.
    fn render_command(&self, job: &CronJobInfo, cx: &mut Context<Self>) -> Div {
        let id = job.id;
        let expanded = self.expanded_commands.contains(&id);
        let command = job.command.to_shell_line(job.mode);
        let first_line = command.lines().next().unwrap_or_default().to_owned();
        let theme = cx.theme();
        let row = row_button(("cron-command", id.0))
            .accessibility_label("Command")
            .aria_expanded(expanded)
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_color(theme.muted_foreground)
                    .child(disclosure_icon(expanded))
                    .child("Command")
                    .when(!expanded, |this| {
                        this.child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .font_family(FONT_FAMILY)
                                .text_color(theme.foreground)
                                .child(first_line),
                        )
                    }),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_command(id);
                cx.notify();
            }));
        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(row)
            .when(expanded, |this| {
                this.child(
                    code_block(command, cx).debug_selector(|| "cron-command-text".to_owned()),
                )
            })
    }

    fn render_run(&self, run: &CronRunInfo, snap: &CronSnapshot, cx: &mut Context<Self>) -> Div {
        let id = run.id;
        let pane = run.pane;
        let has_dir = run.run_dir.is_some();
        let running = run.status == CronRunStatus::Running;
        let has_details = pane.is_none() && (has_dir || running || !run.summary.trim().is_empty());
        let expanded = has_details && self.expanded_runs.contains(&id);
        let mut text = run_line(run, &snap.zone);
        match run.artifact_count {
            0 => {}
            1 => text.push_str(" · 1 file"),
            files => text.push_str(&format!(" · {files} files")),
        }
        let content = div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .items_start()
            .gap(px(6.0))
            .when(has_details, |this| this.child(disclosure_icon(expanded)))
            .child(run_icon(run.status, cx))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .whitespace_normal()
                    .text_color(cx.theme().muted_foreground)
                    .child(text.clone()),
            );
        let row = if pane.is_some() || has_details {
            row_button(("cron-run", id.0))
                .h_auto()
                .min_h(px(24.0))
                .py(px(4.0))
                .accessibility_label(text)
                .when(has_details, |row| row.aria_expanded(expanded))
                .when(pane.is_some(), |row| row.tooltip("Show its pane"))
                .child(content)
                .on_click(cx.listener(move |this, _, _, cx| {
                    match pane {
                        Some(pane) => this.handle.show_pane(pane),
                        None => this.toggle_run(id, has_dir),
                    }
                    cx.notify();
                }))
                .into_any_element()
        } else {
            content.px(px(6.0)).py(px(4.0)).into_any_element()
        };
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(div().flex().items_center().gap(px(4.0)).child(row).when(
                running && pane.is_none(),
                |this| {
                    this.child(
                        text_button(("cron-stop-run", id.0), "Stop")
                            .danger()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.handle.kill_cron_run(id);
                                cx.notify();
                            })),
                    )
                },
            ))
            .when(expanded, |this| {
                this.child(self.render_run_details(run, snap, cx))
            })
    }

    fn render_run_details(
        &self,
        run: &CronRunInfo,
        snap: &CronSnapshot,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = run.id;
        let full_log = self.full_log_runs.contains(&id);
        let artifacts = snap.artifacts.get(&id).filter(|list| !list.is_empty());
        let actions = run.run_dir.is_some().then(|| {
            button_row()
                .justify_start()
                .child(
                    text_button(("cron-full-log", id.0), "Full log")
                        .selected(full_log)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.full_log_runs.remove(&id) {
                                this.full_log_runs.insert(id);
                                this.handle.cron_read_log(id, 0, MAX_FS_READ);
                            }
                            cx.notify();
                        })),
                )
                .when(full_log, |this| {
                    this.child(
                        icon_button(
                            ("cron-refresh-log", id.0),
                            IconName::RefreshCw,
                            "Refresh log",
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.handle.cron_read_log(id, 0, MAX_FS_READ);
                            cx.notify();
                        })),
                    )
                })
                .child(
                    text_button(("cron-open-folder", id.0), "Open folder")
                        .icon(Icon::new(IconName::FolderOpen))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.handle.cron_open_artifact(id, String::new());
                            cx.notify();
                        })),
                )
        });
        let output = if full_log {
            Some(log_text(snap.logs.get(&id)))
        } else {
            Some(run.summary.trim_end().to_owned()).filter(|summary| !summary.is_empty())
        };
        div()
            .pl(px(8.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .children(actions)
            .children(output.map(|text| code_block(text, cx)))
            .when_some(artifacts, |this, artifacts| {
                this.child(div().child("Artifacts")).children(
                    artifacts
                        .iter()
                        .enumerate()
                        .map(|(index, artifact)| render_artifact(id, index, artifact, cx))
                        .collect::<Vec<_>>(),
                )
            })
    }
}

fn render_artifact(
    run: CronRunId,
    index: usize,
    artifact: &CronArtifactInfo,
    cx: &mut Context<CronPanel>,
) -> Div {
    let path = artifact.path.clone();
    div()
        .flex()
        .items_center()
        .gap(px(4.0))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .font_family(FONT_FAMILY)
                .text_color(cx.theme().foreground)
                .child(format!("{path} · {}", format_bytes(artifact.size))),
        )
        .child(
            icon_button(
                SharedString::from(format!("cron-artifact-{}-{index}", run.0)),
                IconName::ExternalLink,
                "Open file",
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.handle.cron_open_artifact(run, path.clone());
                cx.notify();
            })),
        )
}

impl Render for CronPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let snap = self.handle.read(|m| {
            let active_project = m.active_project();
            CronSnapshot {
                active_project,
                jobs: m
                    .cron_jobs
                    .iter()
                    .filter(|j| match self.scope {
                        CronScope::Project => {
                            active_project.is_some() && j.project == active_project
                        }
                        CronScope::Global => j.project.is_none(),
                    })
                    .cloned()
                    .collect(),
                runs: m.cron_runs.clone(),
                artifacts: m.cron_artifacts.clone(),
                logs: m.cron_logs.clone(),
                zone: m.timezone.clone().unwrap_or_else(|| "UTC".to_owned()),
            }
        });
        let toolbar = self.render_toolbar(&snap, cx);
        let question = self
            .confirm_delete
            .as_ref()
            .map(|confirm| self.render_question(confirm, cx));
        let notice = self.notice(&snap);
        let jobs: Vec<Div> = snap
            .jobs
            .iter()
            .filter(|_| notice.is_none())
            .map(|job| self.render_job(job, &snap, cx))
            .collect();
        let message = notice.map(|text| controls::notice(text, cx));
        let theme = cx.theme();

        div()
            .id(match self.scope {
                CronScope::Project => "cron-project-panel",
                CronScope::Global => "cron-global-panel",
            })
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(toolbar)
            .children(question)
            .child(
                div().flex_1().min_h(px(0.0)).child(
                    div()
                        .size_full()
                        .py(px(8.0))
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .children(message)
                        .children(jobs)
                        .overflow_y_scrollbar(),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use trm_proto::{ClientMessage, CronCommand, ServerMessage};

    use super::*;
    use crate::{
        client::TestDaemon,
        workbench::controls::test_support::{assert_fit, click, is_shown, open_narrow},
    };

    const JOB: CronJobId = CronJobId(3);
    const RUN: CronRunId = CronRunId(9);

    #[gpui_kit::test]
    fn a_job_is_deleted_only_with_the_button_and_everything_fits(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        daemon.answer(ServerMessage::CronJobs {
            jobs: vec![CronJobInfo {
                id: JOB,
                project: None,
                name: "a-job-with-a-very-long-name-that-does-not-fit".to_owned(),
                schedule: "daily 03:00".to_owned(),
                command: CronCommand::shell("pg_dump --all-databases --no-owner"),
                mode: CronMode::Background,
                enabled: true,
                next_run: None,
            }],
        });
        daemon.answer(ServerMessage::CronRuns {
            runs: vec![CronRunInfo {
                id: RUN,
                job: JOB,
                started: 0,
                finished: None,
                status: CronRunStatus::Running,
                exit_code: None,
                summary: String::new(),
                pane: None,
                run_dir: Some("/run".to_owned()),
                artifact_count: 2,
            }],
        });
        let handle = daemon.handle();
        let (_, cx) = open_narrow(&daemon, cx, |_, cx| {
            CronPanel::new(CronScope::Global, handle, Rc::default(), cx)
        });

        click(cx, ("cron-job", JOB.0));
        assert!(cx.debug_bounds("cron-command-text").is_none());
        click(cx, ("cron-command", JOB.0));
        assert!(cx.debug_bounds("cron-command-text").is_some());
        click(cx, ("cron-command", JOB.0));
        assert!(cx.debug_bounds("cron-command-text").is_none());

        click(cx, ("cron-run", RUN.0));
        assert_eq!(
            daemon.next_request(),
            Some(ClientMessage::ListCronRunArtifacts { run: RUN })
        );
        click(cx, ("cron-delete", JOB.0));
        assert_fit(
            cx,
            [
                "cron-new".into(),
                ("cron-job", JOB.0).into(),
                ("cron-run-now", JOB.0).into(),
                ("cron-edit", JOB.0).into(),
                ("cron-command", JOB.0).into(),
                ("cron-toggle", JOB.0).into(),
                ("cron-delete", JOB.0).into(),
                ("cron-stop-run", RUN.0).into(),
                ("cron-full-log", RUN.0).into(),
                ("cron-open-folder", RUN.0).into(),
                "cron-delete-cancel".into(),
                "cron-delete-confirm".into(),
            ],
        );

        cx.simulate_keystrokes("enter escape");
        assert!(!is_shown(cx, "cron-delete-confirm"));
        assert_eq!(daemon.next_request(), None);

        click(cx, ("cron-delete", JOB.0));
        click(cx, "cron-delete-confirm");
        assert_eq!(
            daemon.next_request(),
            Some(ClientMessage::DeleteCronJob { job: JOB })
        );
    }
}
