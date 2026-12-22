//! Dockable Projects panel with project lifecycle actions (close, remove, trash folder).

use std::collections::HashSet;

use gpui_kit::{
    App, Context, Div, EventEmitter, FocusHandle, Focusable, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, Render, Window,
    component::{
        button::Button,
        dock::{BasePanel, Panel, PanelEvent},
    },
    div,
    prelude::{
        InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _, Styled as _,
    },
    px, rgb,
};
use trm_proto::{ProjectId, WorkbenchScope};

use super::{catalogue::PROJECTS_PANEL_NAME, small_button};
use crate::{
    BAR_COLOR, BORDER_COLOR, DANGER_COLOR, DIVIDER_COLOR, FOCUS_COLOR, SIDEBAR_COLOR,
    TAB_ACTIVE_COLOR, TEXT_COLOR, TEXT_MUTED, TEXT_PRIMARY,
    client::{Handle, Status},
    daemons::{DaemonId, DaemonManager, DaemonTransport},
    pick_project_folder_with_handle, status_dot,
};

const COLOR_CONNECTED: u32 = 0x22c55e;
const COLOR_CONNECTING: u32 = 0xeab308;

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
    daemons: DaemonManager,
    focus: FocusHandle,
    menu_project: Option<(DaemonId, ProjectId)>,
    confirm: Option<LifecycleConfirm>,
    collapsed: HashSet<DaemonId>,
    adding_remote_for: Option<DaemonId>,
    remote_path_input: String,
}

impl ProjectsPanel {
    pub fn new(handle: Handle, daemons: DaemonManager, cx: &mut Context<Self>) -> Self {
        Self {
            handle,
            daemons,
            focus: cx.focus_handle(),
            menu_project: None,
            confirm: None,
            collapsed: HashSet::new(),
            adding_remote_for: None,
            remote_path_input: String::new(),
        }
    }

    pub fn set_handle(&mut self, handle: Handle) {
        self.handle = handle;
        self.menu_project = None;
        self.confirm = None;
    }

    fn submit_remote_project(&mut self, daemon_id: &DaemonId, path: String, cx: &mut Context<Self>) {
        let trimmed_path = path.trim();
        if trimmed_path.is_empty() {
            return;
        }
        if let Some(handle) = self.daemons.handle_for(daemon_id) {
            let trimmed = trimmed_path.trim_end_matches(['/', '\\']);
            let name = trimmed
                .rsplit(['/', '\\'])
                .find(|s| !s.is_empty())
                .unwrap_or(trimmed)
                .to_owned();
            handle.new_project(name, trimmed_path.to_owned());
        }
        self.adding_remote_for = None;
        self.remote_path_input.clear();
        cx.notify();
    }

    fn navigate_remote_dir(&mut self, daemon_id: &DaemonId, path: Option<String>, cx: &mut Context<Self>) {
        if let Some(handle) = self.daemons.handle_for(daemon_id) {
            handle.browse_dirs(path.clone());
        }
        if let Some(path) = path {
            self.remote_path_input = path;
        }
        cx.notify();
    }

    fn on_confirm_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if let Some(daemon_id) = self.adding_remote_for.clone() {
            let keystroke = &event.keystroke;
            match keystroke.key.as_str() {
                "escape" => {
                    self.adding_remote_for = None;
                    self.remote_path_input.clear();
                    cx.stop_propagation();
                    cx.notify();
                }
                "enter" => {
                    cx.stop_propagation();
                    let typed = self.remote_path_input.trim().to_owned();
                    if !typed.is_empty() {
                        self.navigate_remote_dir(&daemon_id, Some(typed), cx);
                    }
                }
                "backspace" => {
                    self.remote_path_input.pop();
                    cx.stop_propagation();
                    cx.notify();
                }
                _ => {
                    if !(keystroke.modifiers.control || keystroke.modifiers.alt)
                        && let Some(ch) = keystroke.key_char.as_deref()
                    {
                        self.remote_path_input
                            .extend(ch.chars().filter(|c| !c.is_control()));
                        cx.stop_propagation();
                        cx.notify();
                    }
                }
            }
            return;
        }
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
        _: &mut Context<Self>,
    ) -> Option<Vec<Button>> {
        None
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
        let active_daemon = self.daemons.active_id();
        let entries = self.daemons.entries();

        let body: Vec<Div> = entries
            .into_iter()
            .map(|entry| {
                let daemon_id = entry.id.clone();
                let is_active_daemon = daemon_id == active_daemon;
                let expanded = !self.collapsed.contains(&daemon_id);
                let daemon_handle = self.daemons.handle_for(&daemon_id);
                let status = daemon_handle
                    .as_ref()
                    .map(|h| h.read(|m| m.status.clone()));
                let dot_color = match &status {
                    Some(Status::Connected) => COLOR_CONNECTED,
                    Some(Status::Connecting) => COLOR_CONNECTING,
                    Some(Status::Failed(_)) => DANGER_COLOR,
                    None => TEXT_MUTED,
                };
                let arrow = if expanded { "▾" } else { "▸" };
                let is_ssh = matches!(entry.transport, DaemonTransport::Ssh { .. });
                let id_toggle = daemon_id.clone();
                let id_add = daemon_id.clone();
                let handle_for_add = daemon_handle.clone();

                let header_row = div()
                    .flex_none()
                    .h(px(26.0))
                    .px(px(8.0))
                    .bg(rgb(BAR_COLOR))
                    .border_b_1()
                    .border_color(rgb(BORDER_COLOR))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(4.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                    if !this.collapsed.remove(&id_toggle) {
                                        this.collapsed.insert(id_toggle.clone());
                                    }
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(px(11.0))
                                    .text_color(rgb(TEXT_MUTED))
                                    .child(arrow),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .w(px(6.0))
                                    .h(px(6.0))
                                    .rounded(px(3.0))
                                    .bg(rgb(dot_color)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_size(px(11.0))
                                    .text_color(rgb(if is_active_daemon {
                                        TEXT_PRIMARY
                                    } else {
                                        TEXT_COLOR
                                    }))
                                    .child(entry.name.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px(px(6.0))
                            .h(px(18.0))
                            .rounded(px(3.0))
                            .flex()
                            .items_center()
                            .text_size(px(13.0))
                            .text_color(rgb(TEXT_COLOR))
                            .hover(|d| d.bg(rgb(DIVIDER_COLOR)).text_color(rgb(TEXT_PRIMARY)))
                            .cursor_pointer()
                            .child("+")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                    cx.stop_propagation();
                                    this.collapsed.remove(&id_add);
                                    if is_ssh {
                                        this.adding_remote_for = Some(id_add.clone());
                                        this.remote_path_input.clear();
                                        if let Some(handle) = handle_for_add.clone() {
                                            handle.browse_dirs(None);
                                        }
                                        this.focus.focus(window, cx);
                                    } else if let Some(handle) = handle_for_add.clone() {
                                        pick_project_folder_with_handle(handle, cx);
                                    }
                                    cx.notify();
                                }),
                            ),
                    );

                let mut section = div().flex_none().flex().flex_col().child(header_row);
                if !expanded {
                    return section;
                }

                if self.adding_remote_for.as_ref() == Some(&daemon_id) {
                    let remote_dirs = daemon_handle
                        .as_ref()
                        .and_then(|h| h.read(|m| m.remote_dirs.clone()));
                    let current_path = remote_dirs
                        .as_ref()
                        .map(|d| d.path.clone())
                        .unwrap_or_default();
                    let display = if !self.remote_path_input.is_empty() {
                        self.remote_path_input.clone()
                    } else if !current_path.is_empty() {
                        current_path.clone()
                    } else {
                        "Loading…".to_owned()
                    };
                    let color = if self.remote_path_input.is_empty() && current_path.is_empty() {
                        TEXT_MUTED
                    } else {
                        TEXT_PRIMARY
                    };
                    let parent = remote_dirs.as_ref().and_then(|d| d.parent.clone());
                    let go_id = daemon_id.clone();
                    let up_id = daemon_id.clone();
                    let select_id = daemon_id.clone();
                    let select_path = if !self.remote_path_input.trim().is_empty() {
                        self.remote_path_input.trim().to_owned()
                    } else {
                        current_path.clone()
                    };

                    let mut path_bar = div().flex().items_center().gap(px(4.0));
                    if let Some(parent_path) = parent {
                        path_bar = path_bar.child(small_button("↑").on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                this.navigate_remote_dir(&up_id, Some(parent_path.clone()), cx);
                            }),
                        ));
                    }
                    path_bar = path_bar
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .px(px(6.0))
                                .py(px(3.0))
                                .rounded(px(2.0))
                                .bg(rgb(SIDEBAR_COLOR))
                                .text_size(px(11.0))
                                .text_color(rgb(color))
                                .child(display),
                        )
                        .child(small_button("Go").on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                let typed = this.remote_path_input.trim().to_owned();
                                if !typed.is_empty() {
                                    this.navigate_remote_dir(&go_id, Some(typed), cx);
                                }
                            }),
                        ));

                    let mut list = div()
                        .id("remote-dirs-list")
                        .max_h(px(180.0))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap(px(1.0));
                    if let Some(dirs) = remote_dirs {
                        if dirs.entries.is_empty() {
                            list = list.child(
                                div()
                                    .px(px(6.0))
                                    .py(px(4.0))
                                    .text_size(px(11.0))
                                    .text_color(rgb(TEXT_MUTED))
                                    .child("(no subfolders)"),
                            );
                        } else {
                            for name in dirs.entries {
                                let base = dirs.path.trim_end_matches('/');
                                let next_path = if base.is_empty() {
                                    format!("/{name}")
                                } else {
                                    format!("{base}/{name}")
                                };
                                let nav_id = daemon_id.clone();
                                list = list.child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(3.0))
                                        .rounded(px(2.0))
                                        .text_size(px(12.0))
                                        .text_color(rgb(TEXT_COLOR))
                                        .hover(|d| {
                                            d.bg(rgb(DIVIDER_COLOR)).text_color(rgb(TEXT_PRIMARY))
                                        })
                                        .cursor_pointer()
                                        .child(format!("▸ {name}"))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                                this.navigate_remote_dir(
                                                    &nav_id,
                                                    Some(next_path.clone()),
                                                    cx,
                                                );
                                            }),
                                        ),
                                );
                            }
                        }
                    }

                    section = section.child(
                        div()
                            .mx(px(8.0))
                            .my(px(6.0))
                            .p(px(6.0))
                            .rounded(px(3.0))
                            .bg(rgb(BAR_COLOR))
                            .border_1()
                            .border_color(rgb(FOCUS_COLOR))
                            .flex()
                            .flex_col()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(TEXT_MUTED))
                                    .child(format!("Browse folders on {}:", entry.name)),
                            )
                            .child(path_bar)
                            .child(list)
                            .child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .gap(px(4.0))
                                    .child(small_button("Cancel").on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                            this.adding_remote_for = None;
                                            this.remote_path_input.clear();
                                            cx.notify();
                                        }),
                                    ))
                                    .child(
                                        small_button("Open folder")
                                            .border_color(rgb(FOCUS_COLOR))
                                            .text_color(rgb(TEXT_PRIMARY))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(
                                                    move |this, _: &MouseDownEvent, _, cx| {
                                                        this.submit_remote_project(
                                                            &select_id,
                                                            select_path.clone(),
                                                            cx,
                                                        );
                                                    },
                                                ),
                                            ),
                                    ),
                            ),
                    );
                }

                let Some(daemon_handle) = daemon_handle else {
                    return section.child(
                        div()
                            .px(px(12.0))
                            .py(px(8.0))
                            .text_size(px(11.0))
                            .text_color(rgb(TEXT_MUTED))
                            .child("Disconnected"),
                    );
                };

                if let Some(Status::Failed(err)) = status {
                    let retry_id = daemon_id.clone();
                    return section.child(
                        div()
                            .px(px(12.0))
                            .py(px(8.0))
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(DANGER_COLOR))
                                    .child(err),
                            )
                            .child(
                                div().flex().child(small_button("Retry").on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                        this.daemons.reconnect(&retry_id);
                                        cx.notify();
                                    }),
                                )),
                            ),
                    );
                }

                let (active_project, choices) = daemon_handle.read(|m| {
                    (
                        m.active_project(),
                        m.projects
                            .iter()
                            .map(|p| (p.id, p.name.clone(), p.root.clone()))
                            .collect::<Vec<_>>(),
                    )
                });

                if choices.is_empty() {
                    return section.child(
                        div()
                            .px(px(12.0))
                            .py(px(10.0))
                            .text_size(px(11.0))
                            .text_color(rgb(TEXT_MUTED))
                            .child("No projects open. Use + to add a folder."),
                    );
                }

                for (id, name, root) in choices {
                    let active = is_active_daemon && active_project == Some(id);
                    let menu_key = (daemon_id.clone(), id);
                    let menu_open = self.menu_project.as_ref() == Some(&menu_key);
                    let ((tabs, panes, crons), agent_statuses) = daemon_handle.read(|m| {
                        (
                            m.project_destruction_counts(id),
                            m.project_agent_statuses(id),
                        )
                    });
                    let row_daemon_id = daemon_id.clone();
                    let row_handle = daemon_handle.clone();
                    let menu_key_click = menu_key.clone();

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
                                        if this.menu_project.as_ref() == Some(&menu_key_click) {
                                            this.menu_project = None;
                                        } else {
                                            this.daemons.request_switch(&menu_key_click.0);
                                            this.menu_project = Some(menu_key_click.clone());
                                        }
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
                                if !is_active_daemon {
                                    this.daemons.request_switch(&row_daemon_id);
                                }
                                row_handle.select_project(id);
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
                    section = section.child(container);
                }
                section
            })
            .collect();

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
