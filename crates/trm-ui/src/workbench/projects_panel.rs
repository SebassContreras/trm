//! Dockable Projects panel with project lifecycle actions (close, remove, trash folder).

use gpui_kit::{
    App, Context, Div, EventEmitter, FocusHandle, Focusable, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, Render, Window,
    component::{
        IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        dock::{BasePanel, Panel, PanelEvent},
    },
    div,
    prelude::{InteractiveElement as _, ParentElement as _, Styled as _},
    px, rgb,
};
use trm_proto::{ProjectId, WorkbenchScope};

use super::{catalogue::PROJECTS_PANEL_NAME, small_button};
use crate::{
    BAR_COLOR, BORDER_COLOR, DANGER_COLOR, DIVIDER_COLOR, FOCUS_COLOR, SIDEBAR_COLOR,
    TAB_ACTIVE_COLOR, TEXT_COLOR, TEXT_PRIMARY, client::Handle,
    pick_project_folder_with_handle, status_dot,
};

#[derive(Debug, Clone, PartialEq, Eq)]
enum LifecycleConfirm {
    Close {
        project: ProjectId,
        name: String,
        tabs: usize,
        panes: usize,
        crons: usize,
    },
    Remove {
        project: ProjectId,
        name: String,
        tabs: usize,
        panes: usize,
        crons: usize,
    },
    TrashFolder {
        project: ProjectId,
        name: String,
        root: String,
        folder_name: String,
        typed: String,
    },
    SaveTemplate {
        project: ProjectId,
        name: String,
        scope: WorkbenchScope,
        include_commands: bool,
    },
}

pub struct ProjectsPanel {
    handle: Handle,
    focus: FocusHandle,
    menu_project: Option<ProjectId>,
    confirm: Option<LifecycleConfirm>,
}

impl ProjectsPanel {
    pub fn new(handle: Handle, cx: &mut Context<Self>) -> Self {
        Self {
            handle,
            focus: cx.focus_handle(),
            menu_project: None,
            confirm: None,
        }
    }

    fn project_choices(&self) -> Vec<(ProjectId, String, String)> {
        self.handle.read(|m| {
            m.projects
                .iter()
                .map(|p| (p.id, p.name.clone(), p.root.clone()))
                .collect()
        })
    }

    fn on_confirm_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let Some(confirm) = &mut self.confirm else {
            return;
        };
        let keystroke = &event.keystroke;
        match keystroke.key.as_str() {
            "escape" => {
                self.confirm = None;
                cx.stop_propagation();
                cx.notify();
            }
            "backspace" => {
                if let LifecycleConfirm::TrashFolder { typed, .. } = confirm {
                    typed.pop();
                    cx.stop_propagation();
                    cx.notify();
                }
            }
            _ => {
                if let LifecycleConfirm::TrashFolder { typed, .. } = confirm
                    && !(keystroke.modifiers.control || keystroke.modifiers.alt)
                    && let Some(ch) = keystroke.key_char.as_deref()
                {
                    typed.extend(ch.chars().filter(|c| !c.is_control()));
                    cx.stop_propagation();
                    cx.notify();
                }
            }
        }
    }
}

impl BasePanel for ProjectsPanel {
    fn panel_name(&self) -> &'static str {
        PROJECTS_PANEL_NAME
    }

    fn closable(&self, _: &App) -> bool {
        true
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for ProjectsPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Projects"
    }

    fn toolbar_buttons(
        &mut self,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Vec<Button>> {
        let handle = self.handle.clone();
        let add = Button::new("projects-add-folder")
            .icon(IconName::Plus)
            .xsmall()
            .ghost()
            .tooltip("Add project folder")
            .on_click(move |_, _, cx| {
                pick_project_folder_with_handle(handle.clone(), cx);
            });
        let _ = cx;
        Some(vec![add])
    }
}

impl EventEmitter<PanelEvent> for ProjectsPanel {}

impl Focusable for ProjectsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ProjectsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active_project = self.handle.read(|m| m.active_project());
        let choices = self.project_choices();

        let body: Vec<Div> = if choices.is_empty() {
            vec![
                div()
                    .px(px(12.0))
                    .py(px(16.0))
                    .text_size(px(12.0))
                    .text_color(rgb(TEXT_COLOR))
                    .child("No projects open. Use + to add a folder."),
            ]
        } else {
            choices
                .into_iter()
                .map(|(id, name, root)| {
                    let active = active_project == Some(id);
                    let menu_open = self.menu_project == Some(id);
                    let ((tabs, panes, crons), agent_statuses) = self.handle.read(|m| {
                        (
                            m.project_destruction_counts(id),
                            m.project_agent_statuses(id),
                        )
                    });

                    let header = div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(div().flex_1().min_w(px(0.0)).overflow_hidden().child(name.clone()))
                        .child(
                            div()
                                .flex_none()
                                .px(px(6.0))
                                .h(px(20.0))
                                .rounded(px(3.0))
                                .flex()
                                .items_center()
                                .text_size(px(12.0))
                                .text_color(rgb(TEXT_COLOR))
                                .hover(|d| d.bg(rgb(DIVIDER_COLOR)).text_color(rgb(TEXT_PRIMARY)))
                                .child("⋯")
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                        cx.stop_propagation();
                                        this.menu_project = if this.menu_project == Some(id) {
                                            None
                                        } else {
                                            Some(id)
                                        };
                                        cx.notify();
                                    }),
                                ),
                        );

                    let mut row = div()
                        .flex_none()
                        .min_h(px(28.0))
                        .px(px(12.0))
                        .py(px(4.0))
                        .flex()
                        .flex_col()
                        .justify_center()
                        .text_size(px(13.0))
                        .text_color(rgb(if active { TEXT_PRIMARY } else { TEXT_COLOR }))
                        .bg(rgb(if active {
                            TAB_ACTIVE_COLOR
                        } else {
                            SIDEBAR_COLOR
                        }))
                        .cursor_pointer()
                        .child(header)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                this.menu_project = None;
                                this.handle.select_project(id);
                                cx.notify();
                            }),
                        );
                    if !agent_statuses.is_empty() {
                        row = row.child(
                            div()
                                .mt(px(4.0))
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(4.0))
                                .children(agent_statuses.into_iter().map(status_dot)),
                        );
                    }

                    let mut container = div().flex_none().flex().flex_col().child(row);
                    if menu_open {
                        let close_name = name.clone();
                        let remove_name = name.clone();
                        let trash_name = name.clone();
                        let tmpl_global_name = name.clone();
                        let tmpl_proj_name = name.clone();
                        let folder_name = std::path::Path::new(&root)
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| name.clone());

                        container = container.child(
                            div()
                                .mx(px(8.0))
                                .my(px(2.0))
                                .py(px(4.0))
                                .bg(rgb(BAR_COLOR))
                                .border_1()
                                .border_color(rgb(BORDER_COLOR))
                                .rounded(px(4.0))
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .text_size(px(11.0))
                                        .text_color(rgb(TEXT_PRIMARY))
                                        .hover(|d| d.bg(rgb(TAB_ACTIVE_COLOR)))
                                        .cursor_pointer()
                                        .child("Close project")
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                                cx.stop_propagation();
                                                this.menu_project = None;
                                                this.confirm = Some(LifecycleConfirm::Close {
                                                    project: id,
                                                    name: close_name.clone(),
                                                    tabs,
                                                    panes,
                                                    crons,
                                                });
                                                cx.notify();
                                            }),
                                        ),
                                )
                                .child(
                                    div()
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .text_size(px(11.0))
                                        .text_color(rgb(TEXT_PRIMARY))
                                        .hover(|d| d.bg(rgb(TAB_ACTIVE_COLOR)))
                                        .cursor_pointer()
                                        .child("Remove from trm…")
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                                cx.stop_propagation();
                                                this.menu_project = None;
                                                this.confirm = Some(LifecycleConfirm::Remove {
                                                    project: id,
                                                    name: remove_name.clone(),
                                                    tabs,
                                                    panes,
                                                    crons,
                                                });
                                                cx.notify();
                                            }),
                                        ),
                                )
                                .child(
                                    div()
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .text_size(px(11.0))
                                        .text_color(rgb(TEXT_PRIMARY))
                                        .hover(|d| d.bg(rgb(TAB_ACTIVE_COLOR)))
                                        .cursor_pointer()
                                        .child("Save as global template…")
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                                cx.stop_propagation();
                                                this.menu_project = None;
                                                this.confirm = Some(LifecycleConfirm::SaveTemplate {
                                                    project: id,
                                                    name: tmpl_global_name.clone(),
                                                    scope: WorkbenchScope::Global,
                                                    include_commands: false,
                                                });
                                                cx.notify();
                                            }),
                                        ),
                                )
                                .child(
                                    div()
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .text_size(px(11.0))
                                        .text_color(rgb(TEXT_PRIMARY))
                                        .hover(|d| d.bg(rgb(TAB_ACTIVE_COLOR)))
                                        .cursor_pointer()
                                        .child("Save as project template…")
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                                cx.stop_propagation();
                                                this.menu_project = None;
                                                this.confirm = Some(LifecycleConfirm::SaveTemplate {
                                                    project: id,
                                                    name: tmpl_proj_name.clone(),
                                                    scope: WorkbenchScope::Project(id),
                                                    include_commands: false,
                                                });
                                                cx.notify();
                                            }),
                                        ),
                                )
                                .child(
                                    div()
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .text_size(px(11.0))
                                        .text_color(rgb(0xf87171))
                                        .hover(|d| d.bg(rgb(TAB_ACTIVE_COLOR)))
                                        .cursor_pointer()
                                        .child("Move folder to trash…")
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                                cx.stop_propagation();
                                                this.menu_project = None;
                                                this.focus.focus(window, cx);
                                                this.confirm = Some(LifecycleConfirm::TrashFolder {
                                                    project: id,
                                                    name: trash_name.clone(),
                                                    root: root.clone(),
                                                    folder_name: folder_name.clone(),
                                                    typed: String::new(),
                                                });
                                                cx.notify();
                                            }),
                                        ),
                                ),
                        );
                    }
                    container
                })
                .collect()
        };

        let confirm_box = self.confirm.as_ref().map(|confirm| match confirm {
            LifecycleConfirm::Close {
                project,
                name,
                tabs,
                panes,
                crons,
            } => {
                let project = *project;
                div()
                    .mx(px(8.0))
                    .my(px(8.0))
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
                            .child(format!("Close project “{name}”?")),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(TEXT_COLOR))
                            .child(format!(
                                "Ends {tabs} tab(s) and {panes} pane(s), pauses {crons} cron job(s). Data and folder are kept."
                            )),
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
                                    this.confirm = None;
                                    cx.notify();
                                }),
                            ))
                            .child(
                                div()
                                    .px(px(8.0))
                                    .h(px(22.0))
                                    .rounded(px(3.0))
                                    .bg(rgb(FOCUS_COLOR))
                                    .flex()
                                    .items_center()
                                    .text_size(px(11.0))
                                    .text_color(rgb(0xffffff))
                                    .cursor_pointer()
                                    .child("Close project")
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                            this.handle.close_project(project);
                                            this.confirm = None;
                                            cx.notify();
                                        }),
                                    ),
                            ),
                    )
            }
            LifecycleConfirm::Remove {
                project,
                name,
                tabs,
                panes,
                crons,
            } => {
                let project = *project;
                div()
                    .mx(px(8.0))
                    .my(px(8.0))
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
                            .child(format!("Remove “{name}” from trm?")),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(TEXT_COLOR))
                            .child(format!(
                                "Permanently deletes {tabs} tab(s), {panes} pane(s), {crons} cron job(s), runs, and saved layout. Folder on disk stays."
                            )),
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
                                    this.confirm = None;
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
                                    .child("Remove from trm")
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                            this.handle.remove_project(project);
                                            this.confirm = None;
                                            cx.notify();
                                        }),
                                    ),
                            ),
                    )
            }
            LifecycleConfirm::TrashFolder {
                project,
                name,
                root,
                folder_name,
                typed,
            } => {
                let project = *project;
                let matches = typed == folder_name;
                let mut action_btn = div()
                    .px(px(8.0))
                    .h(px(22.0))
                    .rounded(px(3.0))
                    .bg(rgb(if matches { DANGER_COLOR } else { DIVIDER_COLOR }))
                    .flex()
                    .items_center()
                    .text_size(px(11.0))
                    .text_color(rgb(if matches { 0xffffff } else { TEXT_COLOR }))
                    .child("Move folder to trash");
                if matches {
                    action_btn = action_btn.cursor_pointer().on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                            this.handle.remove_project(project);
                            this.handle.delete_project_folder(project);
                            this.confirm = None;
                            cx.notify();
                        }),
                    );
                }
                div()
                    .mx(px(8.0))
                    .my(px(8.0))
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
                            .child(format!("Move “{name}” folder to trash?")),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(TEXT_COLOR))
                            .child(format!(
                                "Removes project from trm and moves {root} to the trash (uses disk until emptied). Type “{folder_name}” to confirm:"
                            )),
                    )
                    .child(
                        div()
                            .px(px(6.0))
                            .py(px(4.0))
                            .rounded(px(3.0))
                            .bg(rgb(SIDEBAR_COLOR))
                            .border_1()
                            .border_color(rgb(if matches { FOCUS_COLOR } else { BORDER_COLOR }))
                            .text_size(px(11.0))
                            .text_color(rgb(TEXT_PRIMARY))
                            .child(if typed.is_empty() {
                                "type folder name…".to_owned()
                            } else {
                                typed.clone()
                            }),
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
                                    this.confirm = None;
                                    cx.notify();
                                }),
                            ))
                            .child(action_btn),
                    )
            }
            LifecycleConfirm::SaveTemplate {
                project,
                name,
                scope,
                include_commands,
            } => {
                let project = *project;
                let scope = *scope;
                let include = *include_commands;
                let scope_label = match scope {
                    WorkbenchScope::Global => "global template",
                    WorkbenchScope::Project(_) => "project template",
                };
                div()
                    .mx(px(8.0))
                    .my(px(8.0))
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
                            .child(format!("Save “{name}” as {scope_label}?")),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(TEXT_COLOR))
                            .child("Only launcher/template commands can be captured (shell-typed commands return as plain shells). Off by default in case arguments hold secrets."),
                    )
                    .child(
                        small_button(if include {
                            "[x] Capture launcher commands"
                        } else {
                            "[ ] Capture launcher commands"
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                if let Some(LifecycleConfirm::SaveTemplate {
                                    include_commands, ..
                                }) = &mut this.confirm
                                {
                                    *include_commands = !*include_commands;
                                }
                                cx.notify();
                            }),
                        ),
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
                                    this.confirm = None;
                                    cx.notify();
                                }),
                            ))
                            .child(
                                div()
                                    .px(px(8.0))
                                    .h(px(22.0))
                                    .rounded(px(3.0))
                                    .bg(rgb(FOCUS_COLOR))
                                    .flex()
                                    .items_center()
                                    .text_size(px(11.0))
                                    .text_color(rgb(0xffffff))
                                    .cursor_pointer()
                                    .child("Save template")
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                            this.handle.save_template(scope, project, include);
                                            this.confirm = None;
                                            cx.notify();
                                        }),
                                    ),
                            ),
                    )
            }
        });

        let (apply_template, has_global_template) = self.handle.read(|m| {
            (
                m.apply_global_template_on_add,
                m.global_template.is_some(),
            )
        });
        let template_opt_in = has_global_template.then(|| {
            div()
                .flex_none()
                .px(px(12.0))
                .py(px(6.0))
                .border_b_1()
                .border_color(rgb(BORDER_COLOR))
                .child(
                    small_button(if apply_template {
                        "[x] Apply global template on + add"
                    } else {
                        "[ ] Apply global template on + add"
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                            this.handle.set_apply_global_template(!apply_template);
                            cx.notify();
                        }),
                    ),
                )
        });

        div()
            .id("projects-panel")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                this.on_confirm_key(event, cx);
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(SIDEBAR_COLOR))
            .children(template_opt_in)
            .children(confirm_box)
            .children(body)
    }
}
