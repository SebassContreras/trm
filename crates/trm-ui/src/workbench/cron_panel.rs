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
    AgentCronCommand, AgentKind, AgentModelInfo, CronArtifactInfo, CronCommand, CronJobId,
    CronJobInfo, CronMode, CronPermission, CronRunId, CronRunInfo, CronRunStatus, MAX_FS_READ,
    ProjectId,
};

use super::{
    catalogue::{CRON_GLOBAL_PANEL_NAME, CRON_PROJECT_PANEL_NAME},
    small_button,
};
use crate::{
    BAR_COLOR, BORDER_COLOR, DANGER_COLOR, DIVIDER_COLOR, FOCUS_COLOR, FONT_FAMILY, SIDEBAR_COLOR,
    TEXT_COLOR, TEXT_PRIMARY,
    client::Handle,
    cron::{
        CronRunner, EFFORT_LEVELS, EFFORT_LEVELS_AGY, MAX_BUDGETS, OUTPUT_FORMATS, PRINT_TIMEOUTS,
        format_datetime, permission_label, permission_options, run_line, split_add_dirs,
    },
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
    AgentName,
    AddDirs,
    FallbackModel,
    AllowedTools,
    JsonSchema,
    Command,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct JobForm {
    editing: Option<CronJobId>,
    project: Option<ProjectId>,
    name: String,
    schedule: String,
    runner: CronRunner,
    model: Option<String>,
    effort: Option<String>,
    permission: CronPermission,
    full_access: bool,
    sandbox: bool,
    no_server: bool,
    restricted: bool,
    worktree: bool,
    no_session_persistence: bool,
    deny_prompts: bool,
    disable_slash_commands: bool,
    print_timeout: Option<String>,
    max_budget_usd: Option<String>,
    output_format: Option<String>,
    agent_name: String,
    add_dirs: String,
    json_schema: String,
    fallback_model: String,
    allowed_tools: String,
    show_advanced: bool,
    sudo: bool,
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
            runner: CronRunner::Shell,
            model: None,
            effort: None,
            permission: CronPermission::Standard,
            full_access: false,
            sandbox: false,
            no_server: false,
            restricted: false,
            worktree: false,
            no_session_persistence: false,
            deny_prompts: false,
            disable_slash_commands: false,
            print_timeout: None,
            max_budget_usd: None,
            output_format: None,
            agent_name: String::new(),
            add_dirs: String::new(),
            json_schema: String::new(),
            fallback_model: String::new(),
            allowed_tools: String::new(),
            show_advanced: false,
            sudo: false,
            command: String::new(),
            mode: CronMode::Background,
            active_field: FormField::Name,
            error: None,
        }
    }

    fn edit_job(job: &CronJobInfo) -> Self {
        match &job.command {
            CronCommand::Shell { command, sudo } => Self {
                editing: Some(job.id),
                project: job.project,
                name: job.name.clone(),
                schedule: job.schedule.clone(),
                runner: CronRunner::Shell,
                sudo: *sudo,
                command: command.clone(),
                mode: job.mode,
                ..Self::new_job(job.project)
            },
            CronCommand::Agent(spec) => {
                let agent_name = spec.agent_name.clone().unwrap_or_default();
                let add_dirs = spec.add_dirs.join(", ");
                let json_schema = spec.json_schema.clone().unwrap_or_default();
                let fallback_model = spec.fallback_model.clone().unwrap_or_default();
                let allowed_tools = spec.allowed_tools.clone().unwrap_or_default();
                let show_advanced = !agent_name.is_empty()
                    || !add_dirs.is_empty()
                    || !json_schema.is_empty()
                    || !fallback_model.is_empty()
                    || !allowed_tools.is_empty()
                    || (spec.agent == AgentKind::Agy && spec.effort.is_some());
                Self {
                    editing: Some(job.id),
                    project: job.project,
                    name: job.name.clone(),
                    schedule: job.schedule.clone(),
                    runner: CronRunner::Agent(spec.agent),
                    model: spec.model.clone(),
                    effort: spec.effort.clone(),
                    permission: spec.permission,
                    full_access: spec.full_access,
                    sandbox: spec.sandbox,
                    no_server: spec.no_server,
                    restricted: spec.restricted,
                    worktree: spec.worktree,
                    no_session_persistence: spec.no_session_persistence,
                    deny_prompts: spec.deny_prompts,
                    disable_slash_commands: spec.disable_slash_commands,
                    print_timeout: spec.print_timeout.clone(),
                    max_budget_usd: spec.max_budget_usd.clone(),
                    output_format: spec.output_format.clone(),
                    agent_name,
                    add_dirs,
                    json_schema,
                    fallback_model,
                    allowed_tools,
                    show_advanced,
                    sudo: false,
                    command: spec.prompt.clone(),
                    mode: job.mode,
                    active_field: FormField::Name,
                    error: None,
                }
            }
        }
    }

    fn effective_mode(&self, scope: CronScope) -> CronMode {
        if scope == CronScope::Global {
            CronMode::Background
        } else {
            self.mode
        }
    }

    fn advanced_count(&self, scope: CronScope) -> usize {
        let is_background = self.effective_mode(scope) == CronMode::Background;
        let mut count = 0;
        if !self.agent_name.trim().is_empty() {
            count += 1;
        }
        if !split_add_dirs(&self.add_dirs).is_empty() {
            count += 1;
        }
        if is_background && !self.json_schema.trim().is_empty() {
            count += 1;
        }
        match self.runner {
            CronRunner::Agent(AgentKind::Agy) => {
                if self.effort.is_some() {
                    count += 1;
                }
            }
            CronRunner::Agent(AgentKind::Claude) => {
                if !self.fallback_model.trim().is_empty() {
                    count += 1;
                }
                if !self.allowed_tools.trim().is_empty() {
                    count += 1;
                }
            }
            CronRunner::Shell => {}
        }
        count
    }

    fn visible_fields(&self, scope: CronScope) -> Vec<FormField> {
        let mut fields = vec![FormField::Name, FormField::Schedule];
        if self.show_advanced
            && let CronRunner::Agent(kind) = self.runner
        {
            fields.push(FormField::AgentName);
            fields.push(FormField::AddDirs);
            if kind == AgentKind::Claude {
                fields.push(FormField::FallbackModel);
                fields.push(FormField::AllowedTools);
            }
            if self.effective_mode(scope) == CronMode::Background {
                fields.push(FormField::JsonSchema);
            }
        }
        fields.push(FormField::Command);
        fields
    }

    fn to_command(&self) -> CronCommand {
        let opt = |s: &str| {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_owned())
        };
        match self.runner {
            CronRunner::Shell => CronCommand::Shell {
                command: self.command.trim().to_owned(),
                sudo: self.sudo,
            },
            CronRunner::Agent(agent) => CronCommand::Agent(Box::new(AgentCronCommand {
                agent,
                model: self.model.clone(),
                effort: self.effort.clone(),
                permission: self.permission,
                full_access: self.full_access,
                sandbox: self.sandbox,
                no_server: self.no_server,
                restricted: self.restricted,
                worktree: self.worktree,
                no_session_persistence: self.no_session_persistence,
                deny_prompts: self.deny_prompts,
                disable_slash_commands: self.disable_slash_commands,
                print_timeout: self.print_timeout.clone(),
                max_budget_usd: self.max_budget_usd.clone(),
                output_format: self.output_format.clone(),
                agent_name: opt(&self.agent_name),
                add_dirs: split_add_dirs(&self.add_dirs),
                json_schema: opt(&self.json_schema),
                fallback_model: opt(&self.fallback_model),
                allowed_tools: opt(&self.allowed_tools),
                prompt: self.command.trim().to_owned(),
            })),
        }
    }

    fn preview_command(&self, scope: CronScope) -> String {
        self.to_command().to_shell_line(self.effective_mode(scope))
    }

    fn active_text_mut(&mut self) -> &mut String {
        match self.active_field {
            FormField::Name => &mut self.name,
            FormField::Schedule => &mut self.schedule,
            FormField::AgentName => &mut self.agent_name,
            FormField::AddDirs => &mut self.add_dirs,
            FormField::FallbackModel => &mut self.fallback_model,
            FormField::AllowedTools => &mut self.allowed_tools,
            FormField::JsonSchema => &mut self.json_schema,
            FormField::Command => &mut self.command,
        }
    }

    fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err("Name is required.".to_owned());
        }
        if self.command.trim().is_empty() {
            return Err(match self.runner {
                CronRunner::Shell => "Command is required.".to_owned(),
                CronRunner::Agent(_) => "Prompt is required.".to_owned(),
            });
        }
        describe_schedule(&self.schedule, "UTC").map(|_| ())
    }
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

struct CronSnapshot {
    active_project: Option<ProjectId>,
    jobs: Vec<CronJobInfo>,
    runs: Vec<CronRunInfo>,
    artifacts: HashMap<CronRunId, Vec<CronArtifactInfo>>,
    logs: HashMap<CronRunId, (String, u64)>,
    zone: String,
    detected_models: Option<Vec<AgentModelInfo>>,
    models_loading: bool,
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
    focus: FocusHandle,
    expanded: HashSet<CronJobId>,
    expanded_runs: HashSet<CronRunId>,
    full_log_runs: HashSet<CronRunId>,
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
            expanded_runs: HashSet::new(),
            full_log_runs: HashSet::new(),
            form: None,
            confirm_delete: None,
            form_request,
        }
    }

    pub fn open_new_job_form(&mut self, project: Option<ProjectId>, cx: &mut Context<Self>) {
        let target = match self.scope {
            CronScope::Global => None,
            CronScope::Project => project,
        };
        self.form = Some(JobForm::new_job(target));
        self.confirm_delete = None;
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

    fn ensure_models_loaded(&self, agent: AgentKind) {
        let should_fetch = self
            .handle
            .read(|m| !m.agent_models.contains_key(&agent) && !m.agent_models_loading.contains(&agent));
        if should_fetch {
            self.handle.list_agent_models(agent);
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
        let mode = form.effective_mode(self.scope);
        let command = form.to_command();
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
                let fields = form.visible_fields(self.scope);
                let next = fields
                    .iter()
                    .position(|f| *f == form.active_field)
                    .map(|idx| fields[(idx + 1) % fields.len()])
                    .unwrap_or(FormField::Name);
                form.active_field = next;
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
        let snap = {
            let form_agent = self.form.as_ref().and_then(|f| match f.runner {
                CronRunner::Agent(kind) => Some(kind),
                CronRunner::Shell => None,
            });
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
                let models = form_agent.and_then(|k| m.agent_models.get(&k).cloned());
                let loading = form_agent.is_some_and(|k| m.agent_models_loading.contains(&k));
                CronSnapshot {
                    active_project: project,
                    jobs,
                    runs: m.cron_runs.clone(),
                    artifacts: m.cron_artifacts.clone(),
                    logs: m.cron_logs.clone(),
                    zone: m.timezone.clone().unwrap_or_else(|| "UTC".to_owned()),
                    detected_models: models,
                    models_loading: loading,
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
            detected_models,
            models_loading,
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
                .gap(px(6.0));

            if form.editing.is_some() {
                box_div = box_div.child(
                    div()
                        .text_size(px(12.0))
                        .text_color(rgb(TEXT_PRIMARY))
                        .child("Edit scheduled job"),
                );
            }

            let runner_row = div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(rgb(TEXT_COLOR))
                        .child("Agent / Runner"),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(4.0))
                        .child(
                            option_chip("Shell", form.runner == CronRunner::Shell).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                    if let Some(f) = &mut this.form {
                                        f.runner = CronRunner::Shell;
                                        f.model = None;
                                        f.effort = None;
                                        f.permission = CronPermission::Standard;
                                        f.full_access = false;
                                        f.sandbox = false;
                                        f.no_server = false;
                                        f.restricted = false;
                                        f.worktree = false;
                                        f.no_session_persistence = false;
                                        f.deny_prompts = false;
                                        f.disable_slash_commands = false;
                                        f.print_timeout = None;
                                        f.max_budget_usd = None;
                                        f.output_format = None;
                                        f.agent_name.clear();
                                        f.add_dirs.clear();
                                        f.json_schema.clear();
                                        f.fallback_model.clear();
                                        f.allowed_tools.clear();
                                        f.show_advanced = false;
                                        f.active_field = FormField::Command;
                                        f.error = None;
                                    }
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            option_chip(
                                "Claude",
                                form.runner == CronRunner::Agent(AgentKind::Claude),
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                    if let Some(f) = &mut this.form {
                                        f.runner = CronRunner::Agent(AgentKind::Claude);
                                        f.model = None;
                                        if f.effort.as_deref() == Some("none") {
                                            f.effort = None;
                                        }
                                        f.sandbox = false;
                                        f.no_server = false;
                                        f.print_timeout = None;
                                        f.error = None;
                                    }
                                    this.ensure_models_loaded(AgentKind::Claude);
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            option_chip("Agy", form.runner == CronRunner::Agent(AgentKind::Agy))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                        if let Some(f) = &mut this.form {
                                            f.runner = CronRunner::Agent(AgentKind::Agy);
                                            f.model = None;
                                            f.effort = None;
                                            f.restricted = false;
                                            f.worktree = false;
                                            f.no_session_persistence = false;
                                            f.deny_prompts = false;
                                            f.max_budget_usd = None;
                                            f.fallback_model.clear();
                                            f.allowed_tools.clear();
                                            if f.permission == CronPermission::DontAsk {
                                                f.permission = CronPermission::Standard;
                                            }
                                            f.error = None;
                                        }
                                        this.ensure_models_loaded(AgentKind::Agy);
                                        cx.notify();
                                    }),
                                ),
                        ),
                );

            box_div = box_div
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
                .child(runner_row);

            if let CronRunner::Agent(agent_kind) = form.runner {
                let mut model_chips = div().flex().flex_row().flex_wrap().gap(px(4.0)).child(
                    option_chip("Default", form.model.is_none()).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                            if let Some(f) = &mut this.form {
                                f.model = None;
                            }
                            cx.notify();
                        }),
                    ),
                );
                if let Some(models) = &detected_models {
                    for m in models {
                        let id = m.id.clone();
                        let selected = form.model.as_deref() == Some(m.id.as_str());
                        model_chips = model_chips.child(
                            option_chip(m.label.clone(), selected).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                    if let Some(f) = &mut this.form {
                                        f.model = Some(id.clone());
                                    }
                                    cx.notify();
                                }),
                            ),
                        );
                    }
                }

                let model_header = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(rgb(TEXT_COLOR))
                            .child(if models_loading {
                                "Model (detecting…)"
                            } else {
                                "Model"
                            }),
                    )
                    .child(
                        div()
                            .px(px(4.0))
                            .text_size(px(10.0))
                            .text_color(rgb(TEXT_COLOR))
                            .hover(|d| d.text_color(rgb(TEXT_PRIMARY)))
                            .cursor_pointer()
                            .child("↻")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                    this.handle.list_agent_models(agent_kind);
                                    cx.notify();
                                }),
                            ),
                    );

                let is_background = form.effective_mode(self.scope) == CronMode::Background;
                let mut mode_chips = div().flex().flex_row().flex_wrap().gap(px(4.0));
                for &perm in permission_options(agent_kind) {
                    let selected = form.permission == perm;
                    mode_chips = mode_chips.child(
                        option_chip(permission_label(perm), selected).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                if let Some(f) = &mut this.form {
                                    f.permission = perm;
                                }
                                cx.notify();
                            }),
                        ),
                    );
                }

                let mut flag_chips = div().flex().flex_row().flex_wrap().gap(px(4.0)).child(
                    option_chip("Full access", form.full_access).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                            if let Some(f) = &mut this.form {
                                f.full_access = !f.full_access;
                            }
                            cx.notify();
                        }),
                    ),
                );
                if agent_kind == AgentKind::Agy {
                    flag_chips = flag_chips
                        .child(option_chip("Sandbox", form.sandbox).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                if let Some(f) = &mut this.form {
                                    f.sandbox = !f.sandbox;
                                }
                                cx.notify();
                            }),
                        ))
                        .child(option_chip("No server", form.no_server).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                if let Some(f) = &mut this.form {
                                    f.no_server = !f.no_server;
                                }
                                cx.notify();
                            }),
                        ));
                    if is_background {
                        flag_chips = flag_chips.child(
                            option_chip("No skills", form.disable_slash_commands).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                    if let Some(f) = &mut this.form {
                                        f.disable_slash_commands = !f.disable_slash_commands;
                                    }
                                    cx.notify();
                                }),
                            ),
                        );
                    }
                } else {
                    flag_chips = flag_chips
                        .child(option_chip("Restricted", form.restricted).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                if let Some(f) = &mut this.form {
                                    f.restricted = !f.restricted;
                                }
                                cx.notify();
                            }),
                        ))
                        .child(option_chip("Worktree", form.worktree).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                if let Some(f) = &mut this.form {
                                    f.worktree = !f.worktree;
                                }
                                cx.notify();
                            }),
                        ))
                        .child(
                            option_chip("No skills", form.disable_slash_commands).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                    if let Some(f) = &mut this.form {
                                        f.disable_slash_commands = !f.disable_slash_commands;
                                    }
                                    cx.notify();
                                }),
                            ),
                        );
                    if is_background {
                        flag_chips = flag_chips
                            .child(
                                option_chip("No history", form.no_session_persistence)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                            if let Some(f) = &mut this.form {
                                                f.no_session_persistence =
                                                    !f.no_session_persistence;
                                            }
                                            cx.notify();
                                        }),
                                    ),
                            )
                            .child(option_chip("Deny prompts", form.deny_prompts).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                    if let Some(f) = &mut this.form {
                                        f.deny_prompts = !f.deny_prompts;
                                    }
                                    cx.notify();
                                }),
                            ));
                    }
                }

                box_div = box_div.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(model_header)
                        .child(model_chips),
                );
                if agent_kind == AgentKind::Claude {
                    let mut effort_chips = div().flex().flex_row().flex_wrap().gap(px(4.0));
                    for level in EFFORT_LEVELS {
                        let label = level.unwrap_or("Default");
                        let selected = form.effort.as_deref() == *level;
                        let level_owned = level.map(str::to_owned);
                        effort_chips = effort_chips.child(option_chip(label, selected).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                if let Some(f) = &mut this.form {
                                    f.effort = level_owned.clone();
                                }
                                cx.notify();
                            }),
                        ));
                    }
                    box_div = box_div.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(rgb(TEXT_COLOR))
                                    .child("Effort"),
                            )
                            .child(effort_chips),
                    );
                }
                box_div = box_div
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(rgb(TEXT_COLOR))
                                    .child("Execution mode"),
                            )
                            .child(mode_chips),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(rgb(TEXT_COLOR))
                                    .child("Flags"),
                            )
                            .child(flag_chips),
                    );

                if is_background {
                    if agent_kind == AgentKind::Agy {
                        let mut timeout_chips = div().flex().flex_row().flex_wrap().gap(px(4.0));
                        for timeout in PRINT_TIMEOUTS {
                            let label = timeout.unwrap_or("None");
                            let selected = form.print_timeout.as_deref() == *timeout;
                            let owned = timeout.map(str::to_owned);
                            timeout_chips = timeout_chips.child(
                                option_chip(label, selected).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                        if let Some(f) = &mut this.form {
                                            f.print_timeout = owned.clone();
                                        }
                                        cx.notify();
                                    }),
                                ),
                            );
                        }
                        if let Some(custom) = form
                            .print_timeout
                            .as_deref()
                            .filter(|v| !PRINT_TIMEOUTS.contains(&Some(*v)))
                        {
                            timeout_chips =
                                timeout_chips.child(option_chip(custom.to_owned(), true));
                        }
                        box_div = box_div.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .text_color(rgb(TEXT_COLOR))
                                        .child("Print timeout (--print-timeout)"),
                                )
                                .child(timeout_chips),
                        );
                    } else {
                        let mut budget_chips = div().flex().flex_row().flex_wrap().gap(px(4.0));
                        for budget in MAX_BUDGETS {
                            let label = match budget {
                                None => "None".to_owned(),
                                Some(v) => format!("${v}"),
                            };
                            let selected = form.max_budget_usd.as_deref() == *budget;
                            let owned = budget.map(str::to_owned);
                            budget_chips = budget_chips.child(
                                option_chip(label, selected).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                        if let Some(f) = &mut this.form {
                                            f.max_budget_usd = owned.clone();
                                        }
                                        cx.notify();
                                    }),
                                ),
                            );
                        }
                        if let Some(custom) = form
                            .max_budget_usd
                            .as_deref()
                            .filter(|v| !MAX_BUDGETS.contains(&Some(*v)))
                        {
                            budget_chips =
                                budget_chips.child(option_chip(format!("${custom}"), true));
                        }
                        box_div = box_div.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .text_color(rgb(TEXT_COLOR))
                                        .child("Max budget (--max-budget-usd)"),
                                )
                                .child(budget_chips),
                        );
                    }

                    let mut fmt_chips = div().flex().flex_row().flex_wrap().gap(px(4.0));
                    for fmt in OUTPUT_FORMATS {
                        let label = fmt.unwrap_or("text");
                        let selected = form.output_format.as_deref() == *fmt;
                        let owned = fmt.map(str::to_owned);
                        fmt_chips = fmt_chips.child(option_chip(label, selected).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                if let Some(f) = &mut this.form {
                                    f.output_format = owned.clone();
                                }
                                cx.notify();
                            }),
                        ));
                    }
                    box_div = box_div.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(rgb(TEXT_COLOR))
                                    .child("Print output (--output-format)"),
                            )
                            .child(fmt_chips),
                    );
                }

                if form.full_access {
                    let msg = if agent_kind == AgentKind::Agy && form.sandbox {
                        "Full access (--dangerously-skip-permissions) bypasses prompts and sandbox restrictions."
                    } else if agent_kind == AgentKind::Claude && form.restricted {
                        "Restricted mode (--restricted) refuses Full access / bypassPermissions."
                    } else {
                        "Bypasses approval prompts (--dangerously-skip-permissions). Use only for trusted tasks."
                    };
                    box_div = box_div.child(
                        div()
                            .text_size(px(10.0))
                            .text_color(rgb(0xf87171))
                            .child(msg),
                    );
                }

                let adv_count = form.advanced_count(self.scope);
                let adv_label = match (form.show_advanced, adv_count) {
                    (true, 0) => "Advanced options ▾".to_owned(),
                    (true, n) => format!("Advanced options ({n}) ▾"),
                    (false, 0) => "Advanced options ▸".to_owned(),
                    (false, n) => format!("Advanced options ({n}) ▸"),
                };
                box_div = box_div.child(
                    div()
                        .text_size(px(10.0))
                        .text_color(rgb(TEXT_COLOR))
                        .hover(|d| d.text_color(rgb(TEXT_PRIMARY)))
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                if let Some(f) = &mut this.form {
                                    f.show_advanced = !f.show_advanced;
                                }
                                cx.notify();
                            }),
                        )
                        .child(adv_label),
                );

                if form.show_advanced {
                    let mut adv_box = div()
                        .pl(px(8.0))
                        .border_l_1()
                        .border_color(rgb(BORDER_COLOR))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(field_row("Agent (--agent)", &form.agent_name, FormField::AgentName))
                        .child(field_row(
                            "Extra dirs (--add-dir, comma-separated)",
                            &form.add_dirs,
                            FormField::AddDirs,
                        ));

                    if agent_kind == AgentKind::Agy {
                        let mut effort_chips = div().flex().flex_row().flex_wrap().gap(px(4.0));
                        for level in EFFORT_LEVELS_AGY {
                            let label = level.unwrap_or("Default");
                            let selected = form.effort.as_deref() == *level;
                            let owned = level.map(str::to_owned);
                            effort_chips = effort_chips.child(
                                option_chip(label, selected).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                        if let Some(f) = &mut this.form {
                                            f.effort = owned.clone();
                                        }
                                        cx.notify();
                                    }),
                                ),
                            );
                        }
                        adv_box = adv_box.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .text_color(rgb(TEXT_COLOR))
                                        .child("Effort override (--effort)"),
                                )
                                .child(effort_chips),
                        );
                    } else {
                        adv_box = adv_box
                            .child(field_row(
                                "Fallback model (--fallback-model, e.g. sonnet,haiku)",
                                &form.fallback_model,
                                FormField::FallbackModel,
                            ))
                            .child(field_row(
                                "Allowed tools (--allowed-tools, e.g. Read,Bash(git *))",
                                &form.allowed_tools,
                                FormField::AllowedTools,
                            ));
                    }

                    if is_background {
                        adv_box = adv_box.child(field_row(
                            "JSON schema (--json-schema, inline JSON or file path)",
                            &form.json_schema,
                            FormField::JsonSchema,
                        ));
                    }

                    box_div = box_div.child(adv_box);
                }

                box_div = box_div
                    .child(field_row("Prompt", &form.command, FormField::Command))
                    .child(
                        div()
                            .p(px(5.0))
                            .rounded(px(3.0))
                            .bg(rgb(SIDEBAR_COLOR))
                            .font_family(FONT_FAMILY)
                            .text_size(px(10.0))
                            .text_color(rgb(TEXT_COLOR))
                            .child(form.preview_command(self.scope)),
                    );
            } else {
                box_div = box_div
                    .child(field_row("Command", &form.command, FormField::Command))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                option_chip("Run with sudo", form.sudo).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                        if let Some(f) = &mut this.form {
                                            f.sudo = !f.sudo;
                                        }
                                        cx.notify();
                                    }),
                                ),
                            ),
                    );
                if form.sudo && form.effective_mode(self.scope) == CronMode::Background {
                    box_div = box_div.child(
                        div()
                            .text_size(px(10.0))
                            .text_color(rgb(0xf87171))
                            .child("Background sudo uses `sudo -n` (requires NOPASSWD in sudoers)."),
                    );
                }
            }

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

            if form.effective_mode(self.scope) == CronMode::Background {
                box_div = box_div.child(
                    div()
                        .text_size(px(10.0))
                        .text_color(rgb(TEXT_COLOR))
                        .child("Save HTML reports or files to $TRM_CRON_ARTIFACTS_DIR."),
                );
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
                                .child(format!("{state_label} · {}", job.schedule)),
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
                                        this.focus.focus(window, cx);
                                        let form = JobForm::edit_job(&job_for_edit);
                                        if let CronRunner::Agent(kind) = form.runner {
                                            this.ensure_models_loaded(kind);
                                        }
                                        this.form = Some(form);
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
