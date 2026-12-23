//! Floating form that creates or edits a scheduled job.

use gpui_kit::{
    App, AppContext as _, Context, Div, Entity, Focusable as _, IntoElement, Render, SharedString,
    Subscription, Window,
    component::{
        ActiveTheme as _, IconName, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
    },
    div,
    prelude::{InteractiveElement as _, ParentElement as _, Styled as _},
    px,
};
use trm_proto::{
    AgentCronCommand, AgentKind, CronCommand, CronJobId, CronJobInfo, CronMode, CronPermission,
    ProjectId,
    schedule::{Schedule, ScheduleError, Weekday, Weekdays},
};

use super::{
    cron_panel::{CronPanel, CronScope},
    floating_panel::FloatingPanel,
};
use crate::{
    client::Handle,
    cron::{CronRunner, EFFORT_LEVELS, output_formats, permission_label, permission_options},
    schedule::{Repeat, ScheduleForm, describe},
};

/// Fewest and most rows the command or prompt field shows; past that it scrolls.
const COMMAND_ROWS: (usize, usize) = (4, 14);

/// Opens the form over the window. `panel` is told when the daemon's data changes, so the form
/// refreshes with it.
pub fn open(
    scope: CronScope,
    handle: Handle,
    job: JobForm,
    panel: &Entity<CronPanel>,
    window: &mut Window,
    cx: &mut App,
) {
    let title = if job.editing.is_some() {
        "Edit scheduled job"
    } else {
        "New scheduled job"
    };
    let form = cx.new(|cx| CronForm::new(scope, handle, job, panel, window, cx));
    let focus = form.read(cx).name.read(cx).focus_handle(cx);
    FloatingPanel::new(title).open(form, focus, window, cx);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobForm {
    editing: Option<CronJobId>,
    project: Option<ProjectId>,
    name: String,
    schedule: ScheduleForm,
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
    output_format: Option<String>,
    sudo: bool,
    command: String,
    mode: CronMode,
    error: Option<String>,
}

impl JobForm {
    pub fn new_job(project: Option<ProjectId>) -> Self {
        Self {
            editing: None,
            project,
            name: String::new(),
            schedule: ScheduleForm::default(),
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
            output_format: None,
            sudo: false,
            command: String::new(),
            mode: CronMode::Background,
            error: None,
        }
    }

    pub fn edit_job(job: &CronJobInfo) -> Self {
        let (schedule, error) = match job.schedule.parse::<Schedule>() {
            Ok(schedule) => (schedule.into(), None),
            Err(e) => (ScheduleForm::default(), Some(schedule_error(job, &e))),
        };
        match &job.command {
            CronCommand::Shell { command, sudo } => Self {
                editing: Some(job.id),
                project: job.project,
                name: job.name.clone(),
                schedule,
                runner: CronRunner::Shell,
                sudo: *sudo,
                command: command.clone(),
                mode: job.mode,
                error,
                ..Self::new_job(job.project)
            },
            CronCommand::Agent(spec) => Self {
                editing: Some(job.id),
                project: job.project,
                name: job.name.clone(),
                schedule,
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
                output_format: spec.output_format.clone(),
                sudo: false,
                command: spec.prompt.clone(),
                mode: job.mode,
                error,
            },
        }
    }

    /// Switches to `runner`, dropping the options it does not take.
    fn select_runner(&mut self, runner: CronRunner) {
        match runner {
            CronRunner::Agent(AgentKind::Claude) => {
                self.runner = runner;
                self.model = None;
                self.sandbox = false;
                self.no_server = false;
            }
            CronRunner::Agent(AgentKind::Agy) => {
                self.runner = runner;
                self.model = None;
                self.effort = None;
                self.restricted = false;
                self.worktree = false;
                self.no_session_persistence = false;
                self.deny_prompts = false;
                if self.permission == CronPermission::DontAsk {
                    self.permission = CronPermission::Standard;
                }
            }
            CronRunner::Shell | CronRunner::Agent(AgentKind::Opencode) => {
                *self = Self {
                    editing: self.editing,
                    name: std::mem::take(&mut self.name),
                    schedule: std::mem::take(&mut self.schedule),
                    runner,
                    sudo: self.sudo,
                    command: std::mem::take(&mut self.command),
                    mode: self.mode,
                    ..Self::new_job(self.project)
                };
            }
        }
    }

    /// Switches between background and pane, dropping what the agent only takes in background.
    fn set_mode(&mut self, mode: CronMode) {
        self.mode = mode;
        if self.runner == CronRunner::Agent(AgentKind::Opencode)
            && self.mode == CronMode::PersistentPane
        {
            self.model = None;
            if self.permission == CronPermission::Plan {
                self.permission = CronPermission::Standard;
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

    fn to_command(&self) -> CronCommand {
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
                output_format: self.output_format.clone(),
                prompt: self.command.trim().to_owned(),
            })),
        }
    }

    fn preview_command(&self, scope: CronScope) -> String {
        self.to_command().to_shell_line(self.effective_mode(scope))
    }

    /// The schedule to save, once every field is usable.
    fn validate(&self, scope: CronScope) -> Result<Schedule, String> {
        if self.name.trim().is_empty() {
            return Err("Name is required.".to_owned());
        }
        if self.command.trim().is_empty() {
            return Err(match self.runner {
                CronRunner::Shell => "Command is required.".to_owned(),
                CronRunner::Agent(_) => "Prompt is required.".to_owned(),
            });
        }
        // The form closes on saving, so what the daemon would reject must be caught here.
        self.to_command().validate(self.effective_mode(scope))?;
        self.schedule.schedule()
    }
}

fn schedule_error(job: &CronJobInfo, error: &ScheduleError) -> String {
    format!("Cannot read the schedule {:?}: {error}", job.schedule)
}

struct CronForm {
    scope: CronScope,
    handle: Handle,
    job: JobForm,
    name: Entity<InputState>,
    amount: Entity<InputState>,
    time: Entity<InputState>,
    command: Entity<TextareaState>,
    _subscriptions: Vec<Subscription>,
}

impl CronForm {
    fn new(
        scope: CronScope,
        handle: Handle,
        mut job: JobForm,
        panel: &Entity<CronPanel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = vec![cx.observe(panel, |_, _, cx| cx.notify())];
        // Each one-line field writes what is typed straight into the job.
        let mut input = |placeholder: &'static str, text: fn(&mut JobForm) -> &mut String| {
            let value = text(&mut job).clone();
            let state = cx.new(|cx| {
                let mut state = InputState::new(window, cx).placeholder(placeholder);
                state.set_value(value, window, cx);
                state
            });
            subscriptions.push(cx.subscribe_in(
                &state,
                window,
                move |this: &mut Self, state, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.save(window, cx),
                    InputEvent::Change => {
                        *text(&mut this.job) = state.read(cx).value().to_string();
                        this.job.error = None;
                        cx.notify();
                    }
                    InputEvent::Focus | InputEvent::Blur => {}
                },
            ));
            state
        };
        let name = input("Job name", |job| &mut job.name);
        let amount = input("5", |job| &mut job.schedule.amount);
        let time = input("09:00", |job| &mut job.schedule.time);
        let command = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx)
                .placeholder("Ctrl+Enter saves the job")
                .auto_grow(COMMAND_ROWS.0, COMMAND_ROWS.1);
            state.set_value(job.command.clone(), window, cx);
            state
        });
        subscriptions.push(cx.subscribe_in(
            &command,
            window,
            |this: &mut Self, state, event: &InputEvent, window, cx| match event {
                // A plain Enter adds a line.
                InputEvent::PressEnter {
                    secondary: true, ..
                } => this.save(window, cx),
                InputEvent::Change => {
                    // Text pasted from Windows keeps its `\r`, which a shell takes as part of the
                    // command.
                    this.job.command = state.read(cx).value().replace("\r\n", "\n");
                    this.job.error = None;
                    cx.notify();
                }
                InputEvent::PressEnter { .. } | InputEvent::Focus | InputEvent::Blur => {}
            },
        ));
        let this = Self {
            scope,
            handle,
            job,
            name,
            amount,
            time,
            command,
            _subscriptions: subscriptions,
        };
        this.load_models();
        this
    }

    /// Asks for the models of the chosen agent unless they are known or on their way.
    fn load_models(&self) {
        let CronRunner::Agent(agent) = self.job.runner else {
            return;
        };
        let missing = self.handle.read(|m| {
            !m.agent_models.contains_key(&agent) && !m.agent_models_loading.contains(&agent)
        });
        if missing {
            self.handle.list_agent_models(agent);
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let schedule = match self.job.validate(self.scope) {
            Ok(schedule) => schedule.to_string(),
            Err(error) => {
                self.job.error = Some(error);
                cx.notify();
                return;
            }
        };
        let name = self.job.name.trim().to_owned();
        let mode = self.job.effective_mode(self.scope);
        let command = self.job.to_command();
        match self.job.editing {
            Some(job) => self.handle.cron_update(job, name, schedule, command, mode),
            None => self
                .handle
                .cron_create(self.job.project, name, schedule, command, mode),
        }
        window.close_dialog(cx);
    }

    /// A choice that applies `edit` to the job when clicked.
    fn chip(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        selected: bool,
        cx: &Context<Self>,
        edit: impl Fn(&mut JobForm) + 'static,
    ) -> Button {
        let id = id.into();
        let selector = id.to_string();
        let chip = Button::new(id)
            .label(label)
            .small()
            .debug_selector(move || selector)
            .on_click(cx.listener(move |this, _, _, cx| {
                edit(&mut this.job);
                this.job.error = None;
                // The choice may have been another agent.
                this.load_models();
                cx.notify();
            }));
        if selected { chip.primary() } else { chip }
    }

    fn schedule_section(&self, cx: &Context<Self>) -> Div {
        let schedule = &self.job.schedule;
        let clock_time = schedule.repeat.is_clock_time();
        let mut section = column(12.0).child(group(
            "Repeat",
            chips().children(Repeat::ALL.map(|repeat| {
                self.chip(
                    format!("cron-repeat-{repeat:?}"),
                    repeat.label(),
                    schedule.repeat == repeat,
                    cx,
                    move |job| job.schedule.repeat = repeat,
                )
            })),
            cx,
        ));
        if schedule.repeat == Repeat::Weekly {
            let days = Weekday::ALL.map(|day| {
                self.chip(
                    format!("cron-day-{day:?}"),
                    day.short_name(),
                    schedule.days.contains(day),
                    cx,
                    move |job| job.schedule.days.toggle(day),
                )
            });
            let presets = [
                ("Weekdays", Weekdays::WORKDAYS),
                ("Weekends", Weekdays::WEEKEND),
            ]
            .map(|(label, days)| {
                self.chip(
                    format!("cron-days-{label}"),
                    label,
                    schedule.days == days,
                    cx,
                    move |job| job.schedule.days = days,
                )
            });
            section = section.child(group(
                "Run on",
                column(4.0)
                    .child(chips().children(days))
                    .child(chips().children(presets)),
                cx,
            ));
        }
        let input = if clock_time { &self.time } else { &self.amount };
        let (summary, color) = match schedule.schedule() {
            Ok(picked) if clock_time => {
                let zone = self.handle.read(|m| m.timezone.clone());
                let zone = zone.unwrap_or_else(|| "UTC".to_owned());
                (
                    format!("{} ({zone})", describe(picked)),
                    cx.theme().muted_foreground,
                )
            }
            Ok(picked) => (describe(picked), cx.theme().muted_foreground),
            Err(error) => (error, cx.theme().danger),
        };
        section.child(group(
            schedule.field_label(),
            column(4.0)
                .child(Input::new(input))
                .child(div().text_xs().text_color(color).child(summary)),
            cx,
        ))
    }

    fn runner_section(&self, cx: &Context<Self>) -> Div {
        let runners = [
            ("Shell", CronRunner::Shell),
            ("Claude", CronRunner::Agent(AgentKind::Claude)),
            ("Agy", CronRunner::Agent(AgentKind::Agy)),
            ("OpenCode", CronRunner::Agent(AgentKind::Opencode)),
        ];
        group(
            "Agent / Runner",
            chips().children(runners.map(|(label, runner)| {
                self.chip(
                    format!("cron-runner-{label}"),
                    label,
                    self.job.runner == runner,
                    cx,
                    move |job| job.select_runner(runner),
                )
            })),
            cx,
        )
    }

    fn model_group(&self, agent: AgentKind, cx: &Context<Self>) -> Div {
        let (models, loading) = self.handle.read(|m| {
            (
                m.agent_models.get(&agent).cloned().unwrap_or_default(),
                m.agent_models_loading.contains(&agent),
            )
        });
        let selected = self.job.model.as_deref();
        let default = self.chip("cron-model", "Default", selected.is_none(), cx, |job| {
            job.model = None;
        });
        let detected = models.into_iter().map(|model| {
            let id = model.id;
            self.chip(
                format!("cron-model-{id}"),
                model.label,
                selected == Some(id.as_str()),
                cx,
                move |job| job.model = Some(id.clone()),
            )
        });
        let refresh = Button::new("cron-models-refresh")
            .icon(IconName::RefreshCw)
            .small()
            .ghost()
            .loading(loading)
            .tooltip("Detect models again")
            .on_click(cx.listener(move |this, _, _, cx| {
                this.handle.list_agent_models(agent);
                cx.notify();
            }));
        group(
            "Model",
            chips().child(default).children(detected).child(refresh),
            cx,
        )
    }

    /// Chips for one optional setting where `None` is the agent's default.
    fn option_group(
        &self,
        title: &'static str,
        default: &'static str,
        options: &'static [Option<&'static str>],
        field: fn(&mut JobForm) -> &mut Option<String>,
        current: Option<&str>,
        cx: &Context<Self>,
    ) -> Div {
        group(
            title,
            chips().children(options.iter().map(|&option| {
                let label = option.unwrap_or(default);
                self.chip(
                    format!("cron-{title}-{label}"),
                    label,
                    current == option,
                    cx,
                    move |job| *field(job) = option.map(str::to_owned),
                )
            })),
            cx,
        )
    }

    fn flags_group(&self, agent: AgentKind, background: bool, cx: &Context<Self>) -> Div {
        type Flag = (&'static str, fn(&mut JobForm) -> &mut bool);
        let full_access: Flag = ("Full access", |job| &mut job.full_access);
        let no_skills: Flag = ("No skills", |job| &mut job.disable_slash_commands);
        let mut flags = vec![full_access];
        match agent {
            AgentKind::Agy => {
                flags.push(("Sandbox", |job| &mut job.sandbox));
                flags.push(("No server", |job| &mut job.no_server));
                if background {
                    flags.push(no_skills);
                }
            }
            AgentKind::Claude => {
                flags.push(("Restricted", |job| &mut job.restricted));
                flags.push(("Worktree", |job| &mut job.worktree));
                flags.push(no_skills);
                if background {
                    flags.push(("No history", |job| &mut job.no_session_persistence));
                    flags.push(("Deny prompts", |job| &mut job.deny_prompts));
                }
            }
            AgentKind::Opencode => {}
        }
        let mut job = self.job.clone();
        group(
            "Flags",
            chips().children(flags.into_iter().map(|(label, flag)| {
                let on = *flag(&mut job);
                self.chip(format!("cron-flag-{label}"), label, on, cx, move |job| {
                    let value = flag(job);
                    *value = !*value;
                })
            })),
            cx,
        )
    }

    fn agent_section(&self, agent: AgentKind, cx: &Context<Self>) -> Div {
        let job = &self.job;
        let mode = job.effective_mode(self.scope);
        let background = mode == CronMode::Background;
        let mut section = column(12.0);
        // The OpenCode TUI has no model flag, only `opencode run` does.
        if background || agent != AgentKind::Opencode {
            section = section.child(self.model_group(agent, cx));
        }
        if agent == AgentKind::Claude {
            section = section.child(self.option_group(
                "Effort",
                "Default",
                EFFORT_LEVELS,
                |job| &mut job.effort,
                job.effort.as_deref(),
                cx,
            ));
        }
        section = section.child(group(
            "Execution mode",
            chips().children(permission_options(agent, mode).iter().map(|&permission| {
                self.chip(
                    format!("cron-permission-{permission:?}"),
                    permission_label(permission),
                    job.permission == permission,
                    cx,
                    move |job| job.permission = permission,
                )
            })),
            cx,
        ));
        if agent != AgentKind::Opencode {
            section = section.child(self.flags_group(agent, background, cx));
        }
        if background {
            section = section.child(self.option_group(
                "Output format",
                "text",
                output_formats(agent),
                |job| &mut job.output_format,
                job.output_format.as_deref(),
                cx,
            ));
        }
        if job.full_access {
            let warning = if agent == AgentKind::Agy && job.sandbox {
                "Full access (--dangerously-skip-permissions) bypasses prompts and sandbox restrictions."
            } else if agent == AgentKind::Claude && job.restricted {
                "Restricted mode (--restricted) refuses Full access / bypassPermissions."
            } else {
                "Bypasses approval prompts (--dangerously-skip-permissions). Use only for trusted tasks."
            };
            section = section.child(note(warning, cx).text_color(cx.theme().danger));
        }
        section
            .child(group("Prompt", self.command_field(), cx))
            .child(
                note(job.preview_command(self.scope), cx)
                    .p(px(8.0))
                    .rounded(cx.theme().radius)
                    .bg(cx.theme().muted),
            )
    }

    fn command_field(&self) -> Div {
        div()
            .debug_selector(|| "cron-command".to_owned())
            .child(Textarea::new(&self.command))
    }

    fn shell_section(&self, cx: &Context<Self>) -> Div {
        let mut section = column(12.0)
            .child(group("Command", self.command_field(), cx))
            .child(chips().child(self.chip(
                "cron-sudo",
                "Run with sudo",
                self.job.sudo,
                cx,
                |job| job.sudo = !job.sudo,
            )));
        if self.job.sudo && self.job.command.trim().contains('\n') {
            section = section.child(
                note("sudo applies only to the first line.", cx).text_color(cx.theme().danger),
            );
        }
        if self.job.sudo && self.job.effective_mode(self.scope) == CronMode::Background {
            return section.child(
                note(
                    "Background sudo uses `sudo -n` (requires NOPASSWD in sudoers).",
                    cx,
                )
                .text_color(cx.theme().danger),
            );
        }
        section
    }

    fn mode_group(&self, cx: &Context<Self>) -> Div {
        let modes = [
            ("Background", CronMode::Background),
            ("Pane", CronMode::PersistentPane),
        ];
        group(
            "Run in",
            chips().children(modes.map(|(label, mode)| {
                self.chip(
                    format!("cron-mode-{label}"),
                    label,
                    self.job.mode == mode,
                    cx,
                    move |job| job.set_mode(mode),
                )
            })),
            cx,
        )
    }
}

fn column(gap: f32) -> Div {
    div().flex().flex_col().gap(px(gap))
}

fn chips() -> Div {
    div().flex().flex_wrap().items_center().gap(px(4.0))
}

fn note(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

/// A control under its label.
fn group(label: &'static str, control: impl IntoElement, cx: &App) -> Div {
    column(4.0).child(note(label, cx)).child(control)
}

impl Render for CronForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut form = column(12.0)
            .text_sm()
            .child(group("Name", Input::new(&self.name), cx))
            .child(self.schedule_section(cx))
            .child(self.runner_section(cx))
            .child(match self.job.runner {
                CronRunner::Shell => self.shell_section(cx),
                CronRunner::Agent(agent) => self.agent_section(agent, cx),
            });
        if self.scope == CronScope::Project {
            form = form.child(self.mode_group(cx));
        }
        if self.job.effective_mode(self.scope) == CronMode::Background {
            form = form.child(note(
                "Save HTML reports or files to $TRM_CRON_ARTIFACTS_DIR.",
                cx,
            ));
        }
        form.children(
            self.job
                .error
                .clone()
                .map(|error| div().text_color(cx.theme().danger).child(error)),
        )
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(
                    Button::new("cron-cancel")
                        .label("Cancel")
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
                .child(
                    Button::new("cron-save")
                        .label("Save job")
                        .primary()
                        .debug_selector(|| "cron-save".to_owned())
                        .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use gpui_kit::{ClipboardItem, Modifiers, TestAppContext, VisualTestContext, component::Root};
    use trm_proto::{ClientMessage, MAX_CRON_COMMAND_LEN};

    use super::*;
    use crate::client::TestDaemon;

    fn click(cx: &mut VisualTestContext, id: &'static str) {
        cx.run_until_parked();
        let bounds = cx.debug_bounds(id);
        assert!(bounds.is_some(), "{id} is not on screen");
        if let Some(bounds) = bounds {
            cx.simulate_click(bounds.center(), Modifiers::default());
        }
    }

    /// The form for a new global job, with the keyboard on the name.
    fn open_new_job<'a>(
        daemon: &TestDaemon,
        cx: &'a mut TestAppContext,
    ) -> &'a mut VisualTestContext {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(cx);
        });
        let handle = daemon.handle();
        let mut opened = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let panel = cx
                .new(|cx| CronPanel::new(CronScope::Global, handle, Rc::new(Cell::new(None)), cx));
            opened = Some(panel.clone());
            Root::new(panel, window, cx)
        });
        cx.update(|window, cx| {
            if let Some(panel) = &opened {
                panel.update(cx, |panel, cx| panel.open_new_job_form(None, window, cx));
            }
        });
        cx.run_until_parked();
        cx.update(|window, cx| assert!(window.has_active_dialog(cx)));
        cx
    }

    #[gpui_kit::test]
    fn a_command_keeps_its_lines_and_ctrl_enter_saves_it(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let cx = open_new_job(&daemon, cx);
        cx.simulate_input("report");
        click(cx, "cron-command");
        cx.simulate_input("cd app");
        cx.simulate_keystrokes("enter");
        cx.write_to_clipboard(ClipboardItem::new_string("make a\r\nmake b".to_owned()));
        cx.simulate_keystrokes("ctrl-v");
        cx.run_until_parked();
        cx.update(|window, cx| assert!(window.has_active_dialog(cx)));
        assert_eq!(daemon.next_request(), None);

        // A command the daemon would reject does not close the form, which would lose it.
        cx.write_to_clipboard(ClipboardItem::new_string("a".repeat(MAX_CRON_COMMAND_LEN)));
        cx.simulate_keystrokes("ctrl-v ctrl-enter");
        cx.run_until_parked();
        cx.update(|window, cx| assert!(window.has_active_dialog(cx)));
        assert_eq!(daemon.next_request(), None);

        cx.simulate_keystrokes("ctrl-z ctrl-enter");
        cx.run_until_parked();
        let saved = daemon.next_request();
        assert!(
            matches!(
                &saved,
                Some(ClientMessage::CreateCronJob { command, .. })
                    if *command == CronCommand::shell("cd app\nmake a\nmake b")
            ),
            "{saved:?}"
        );
        cx.update(|window, cx| assert!(!window.has_active_dialog(cx)));
    }

    #[gpui_kit::test]
    fn a_weekly_job_is_picked_in_the_floating_form_and_created(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let cx = open_new_job(&daemon, cx);

        // The name has the keyboard. Enter reports what is missing and keeps the form open.
        cx.simulate_input("report");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.update(|window, cx| assert!(window.has_active_dialog(cx)));
        assert_eq!(daemon.next_request(), None);

        click(cx, "cron-repeat-Weekly");
        click(cx, "cron-day-Thursday");
        click(cx, "cron-command");
        cx.simulate_input("make report");
        click(cx, "cron-save");
        cx.run_until_parked();
        assert_eq!(
            daemon.next_request(),
            Some(ClientMessage::CreateCronJob {
                project: None,
                name: "report".to_owned(),
                schedule: "weekly mon,thu 09:00".to_owned(),
                command: CronCommand::shell("make report"),
                mode: CronMode::Background,
            })
        );
        cx.update(|window, cx| assert!(!window.has_active_dialog(cx)));
    }

    #[test]
    fn opencode_pane_jobs_never_carry_background_only_options() {
        let mut form = JobForm::new_job(None);
        form.command = "check logs".to_owned();
        form.full_access = true;
        form.select_runner(CronRunner::Agent(AgentKind::Opencode));
        assert_eq!(form.command, "check logs");
        assert!(!form.full_access);

        form.model = Some("opencode/big-pickle".to_owned());
        form.permission = CronPermission::Plan;
        assert!(form.to_command().validate(form.mode).is_ok());
        form.set_mode(CronMode::PersistentPane);
        assert!(form.to_command().validate(form.mode).is_ok());
    }
}
