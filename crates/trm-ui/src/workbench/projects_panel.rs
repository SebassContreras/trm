//! Dockable Projects panel with project lifecycle actions (close, remove, trash folder).

use std::{collections::HashSet, path::Path, rc::Rc};

use gpui_kit::{
    AnyElement, App, AppContext as _, ClickEvent, Context, DismissEvent, Div, Entity, EventEmitter,
    FocusHandle, Focusable, IntoElement, KeyDownEvent, Pixels, Point, Render, SharedString,
    Subscription, WeakEntity, Window, anchored,
    assets::IconName,
    base::POPUP_PRIORITY,
    component::{
        ActiveTheme as _, Disableable as _, FocusTrapElement as _, Icon, Selectable as _,
        Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        dock::{BasePanel, Panel, PanelEvent},
        input::{Input, InputEvent, InputState},
        menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
        scroll::ScrollableElement as _,
    },
    deferred, div,
    prelude::{
        FluentBuilder as _, InteractiveElement as _, ParentElement as _,
        StatefulInteractiveElement as _, Styled as _,
    },
    px,
};
use trm_proto::{ProjectId, WorkbenchScope};

use super::{
    cards::status_label,
    catalogue::PROJECTS_PANEL_NAME,
    controls::{
        self, agent_state_logo, button_row, confirm_card, connection_status, disclosure_icon,
        icon_button, keep_control_keys, row_button, text_button,
    },
    folder_picker,
    project_drag::{DraggedProject, DropPlace, move_to},
    tool_panel::ToolPanel,
};
use crate::{
    client::{Handle, Status},
    daemons::{DaemonEntry, DaemonId, DaemonManager},
};

/// What the user is asked to confirm about one project.
enum Question {
    Close,
    Remove,
    TrashFolder {
        root: String,
        folder_name: String,
        /// Where the user types the name of the folder.
        typed: Entity<InputState>,
        _typed_events: Subscription,
    },
    SaveTemplate {
        scope: WorkbenchScope,
        include_commands: bool,
    },
}

struct Confirm {
    /// The daemon of the project, which may not be the active one.
    handle: Handle,
    project: ProjectId,
    name: String,
    question: Question,
    /// Holds Tab inside the question, so that it cannot wander into the terminal.
    focus: FocusHandle,
}

/// A project as the panel lists it.
#[derive(Clone)]
struct ProjectRow {
    id: ProjectId,
    name: String,
    root: String,
}

/// The actions of a project, open where it was clicked.
struct OpenMenu {
    view: Entity<PopupMenu>,
    position: Point<Pixels>,
    /// Gets the focus back when the menu closes, usually the terminal.
    previous_focus: Option<FocusHandle>,
    _dismissed: Subscription,
}

pub struct ProjectsPanel {
    handle: Handle,
    daemons: DaemonManager,
    focus: FocusHandle,
    confirm: Option<Confirm>,
    menu: Option<OpenMenu>,
    /// The card of the last project dragged.
    card: WeakEntity<DraggedProject>,
    collapsed: HashSet<DaemonId>,
}

impl ProjectsPanel {
    pub fn new(handle: Handle, daemons: DaemonManager, cx: &mut Context<Self>) -> Self {
        Self {
            handle,
            daemons,
            focus: cx.focus_handle(),
            confirm: None,
            menu: None,
            card: WeakEntity::new_invalid(),
            collapsed: HashSet::new(),
        }
    }

    fn ask(
        &mut self,
        handle: Handle,
        project: &ProjectRow,
        question: Question,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = cx.focus_handle();
        match &question {
            Question::TrashFolder { typed, .. } => {
                typed.update(cx, |typed, cx| typed.focus(window, cx));
            }
            _ => focus.focus(window, cx),
        }
        self.confirm = Some(Confirm {
            handle,
            project: project.id,
            name: project.name.clone(),
            question,
            focus,
        });
        cx.notify();
    }

    fn ask_to_trash(
        &mut self,
        handle: Handle,
        project: &ProjectRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let folder_name = Path::new(&project.root).file_name().map_or_else(
            || project.name.clone(),
            |n| n.to_string_lossy().into_owned(),
        );
        let typed = cx.new(|cx| InputState::new(window, cx).placeholder("Folder name"));
        let events = cx.subscribe(&typed, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let question = Question::TrashFolder {
            root: project.root.clone(),
            folder_name,
            typed,
            _typed_events: events,
        };
        self.ask(handle, project, question, window, cx);
    }

    fn close_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Does what the open question asks about.
    fn accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(confirm) = &self.confirm else {
            return;
        };
        let (handle, project) = (&confirm.handle, confirm.project);
        match &confirm.question {
            Question::Close => handle.close_project(project),
            Question::Remove => handle.remove_project(project),
            Question::TrashFolder { .. } => {
                handle.remove_project(project);
                handle.delete_project_folder(project);
            }
            Question::SaveTemplate {
                scope,
                include_commands,
            } => handle.save_template(*scope, project, *include_commands),
        }
        self.close_question(window, cx);
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm.is_some() && event.keystroke.key == "escape" {
            self.close_question(window, cx);
            cx.stop_propagation();
            return;
        }
        keep_control_keys(&self.focus, window, cx);
    }

    fn render_question(&self, confirm: &Confirm, cx: &mut Context<Self>) -> AnyElement {
        let name = &confirm.name;
        let (tabs, panes, crons) = confirm
            .handle
            .read(|m| m.project_destruction_counts(confirm.project));
        let (title, consequences, accept) = match &confirm.question {
            Question::Close => (
                format!("Close project “{name}”?"),
                format!(
                    "Ends {tabs} tab(s) and {panes} pane(s), pauses {crons} cron job(s). Data and folder are kept."
                ),
                "Close project",
            ),
            Question::Remove => (
                format!("Remove “{name}” from trm?"),
                format!(
                    "Permanently deletes {tabs} tab(s), {panes} pane(s), {crons} cron job(s), runs, and saved layout. Folder on disk stays."
                ),
                "Remove from trm",
            ),
            Question::TrashFolder {
                root, folder_name, ..
            } => (
                format!("Move “{name}” folder to trash?"),
                format!(
                    "Removes project from trm and moves {root} to the trash (uses disk until emptied). Type “{folder_name}” to confirm:"
                ),
                "Move folder to trash",
            ),
            Question::SaveTemplate { scope, .. } => (
                match scope {
                    WorkbenchScope::Global => format!("Save “{name}” as global template?"),
                    WorkbenchScope::Project(_) => format!("Save “{name}” as project template?"),
                },
                "Only launcher/template commands can be captured (shell-typed commands return as plain shells). Off by default in case arguments hold secrets.".to_owned(),
                "Save template",
            ),
        };
        let accept = text_button("project-confirm", accept)
            .on_click(cx.listener(|panel, _, window, cx| panel.accept(window, cx)));
        let accept = match &confirm.question {
            Question::Close | Question::SaveTemplate { .. } => accept.primary(),
            Question::Remove => accept.danger(),
            Question::TrashFolder {
                folder_name, typed, ..
            } => accept
                .danger()
                .disabled(typed.read(cx).value().as_ref() != folder_name.as_str()),
        };
        confirm_card(title, consequences, cx)
            .map(|card| match &confirm.question {
                Question::Close | Question::Remove => card,
                Question::TrashFolder { typed, .. } => {
                    card.child(Input::new(typed).small().aria_label("Folder name"))
                }
                Question::SaveTemplate {
                    include_commands, ..
                } => card.child(
                    Checkbox::new("project-template-commands")
                        .label("Capture launcher commands")
                        .small()
                        .text_xs()
                        .checked(*include_commands)
                        .on_change(cx.listener(|panel, checked: &bool, _, cx| {
                            if let Some(Confirm {
                                question:
                                    Question::SaveTemplate {
                                        include_commands, ..
                                    },
                                ..
                            }) = &mut panel.confirm
                            {
                                *include_commands = *checked;
                                cx.notify();
                            }
                        })),
                ),
            })
            .child(
                button_row()
                    .child(text_button("project-cancel", "Cancel").on_click(
                        cx.listener(|panel, _, window, cx| panel.close_question(window, cx)),
                    ))
                    .child(accept),
            )
            .focus_trap("project-question", &confirm.focus)
            .into_any_element()
    }

    /// The daemon's name, which folds its projects, and the button that adds one.
    fn render_daemon_header(
        &self,
        entry: &DaemonEntry,
        handle: Option<&Handle>,
        status: Option<&Status>,
        cx: &mut Context<Self>,
    ) -> Div {
        let (icon, color, word) = connection_status(status, cx);
        let theme = cx.theme();
        let expanded = !self.collapsed.contains(&entry.id);
        let name_color = if entry.id == self.daemons.active_id() {
            theme.foreground
        } else {
            theme.muted_foreground
        };
        let toggled = entry.id.clone();
        let (added, opened) = (entry.clone(), handle.cloned());
        div()
            .flex_none()
            .px(px(4.0))
            .py(px(2.0))
            .bg(theme.secondary)
            .border_b_1()
            .border_color(theme.border)
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(
                row_button("daemon-projects")
                    .aria_expanded(expanded)
                    .accessibility_label(format!("{}, {word}", entry.name))
                    .tooltip(format!("{} · {word}", entry.name))
                    .child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(disclosure_icon(expanded).text_color(theme.muted_foreground))
                            .child(div().flex_none().text_color(color).child(icon))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_color(name_color)
                                    .child(entry.name.clone()),
                            ),
                    )
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        if !panel.collapsed.remove(&toggled) {
                            panel.collapsed.insert(toggled.clone());
                        }
                        cx.notify();
                    })),
            )
            .child(
                icon_button("project-add", IconName::Plus, "Open folder as project")
                    .disabled(handle.is_none())
                    .on_click(cx.listener(move |panel, _, window, cx| {
                        panel.collapsed.remove(&added.id);
                        if let Some(handle) = opened.clone() {
                            folder_picker::open(handle, &added.name, &added.transport, window, cx);
                        }
                        cx.notify();
                    })),
            )
    }

    /// What there is instead of projects, if there are none to show.
    fn render_daemon_notice(
        &self,
        id: &DaemonId,
        status: Option<&Status>,
        no_projects: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let theme = cx.theme();
        let notice = |text: &'static str| Some(controls::notice(text, cx));
        match status {
            None => notice("Disconnected. Connect it from the Daemons panel."),
            Some(Status::Failed(error)) => {
                let id = id.clone();
                Some(
                    div()
                        .p(px(12.0))
                        .text_xs()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap(px(8.0))
                        .child(div().text_color(theme.danger).child(error.clone()))
                        .child(
                            text_button("project-reconnect", "Reconnect")
                                .icon(Icon::new(IconName::RefreshCw))
                                .on_click(cx.listener(move |panel, _, _, cx| {
                                    panel.daemons.reconnect(&id);
                                    cx.notify();
                                })),
                        ),
                )
            }
            Some(Status::Connecting) if no_projects => notice("Connecting…"),
            Some(Status::Connected) if no_projects => {
                notice("No projects open. Use + to open a folder.")
            }
            Some(Status::Connecting | Status::Connected) => None,
        }
    }

    fn render_project(
        &self,
        place: DropPlace,
        projects: &Rc<[ProjectRow]>,
        active: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (daemon, handle, index) = (&place.daemon, &place.handle, place.target);
        let project = &projects[index];
        let agents = handle.read(|m| m.project_agents(project.id));
        let theme = cx.theme();
        let color = if active {
            theme.foreground
        } else {
            theme.muted_foreground
        };
        // The logos of the agents and their colors, in words.
        let in_words: Vec<String> = agents
            .iter()
            .map(|(agent, status)| format!("{}: {}", agent.name(), status_label(*status)))
            .collect();
        let described = |text: &str| match in_words.as_slice() {
            [] => text.to_owned(),
            agents => format!("{text}\n{}", agents.join("\n")),
        };
        let id = project.id;
        let (row_daemon, row_handle, row_projects) =
            (daemon.clone(), handle.clone(), Rc::clone(projects));
        let row =
            row_button(("project", id.0))
                .h_auto()
                .min_h(px(28.0))
                .py(px(4.0))
                .selected(active)
                .aria_selected(active)
                .accessibility_label(described(&project.name))
                .tooltip(described(&project.root))
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .w_full()
                                .truncate()
                                .text_sm()
                                .text_color(color)
                                .child(project.name.clone()),
                        )
                        .when(!agents.is_empty(), |this| {
                            this.child(
                                div().flex().flex_wrap().gap(px(4.0)).children(
                                    agents
                                        .into_iter()
                                        .map(|(agent, status)| agent_state_logo(agent, status, cx)),
                                ),
                            )
                        }),
                )
                .on_click(cx.listener(move |panel, event: &ClickEvent, window, cx| {
                    if active {
                        let position = event.position();
                        panel.open_menu(&row_handle, &row_projects, index, position, window, cx);
                        return;
                    }
                    if row_daemon != panel.daemons.active_id() {
                        panel.daemons.request_switch(&row_daemon);
                    }
                    row_handle.select_project(id);
                    cx.notify();
                }));

        let panel = cx.weak_entity();
        let (menu_panel, menu_handle, menu_projects) =
            (panel.clone(), handle.clone(), Rc::clone(projects));
        place
            .clone()
            .on_row(div().id(("project-row", id.0)))
            .flex_none()
            .py(px(2.0))
            .when(self.is_dragged(daemon, id, cx), |this| this.opacity(0.4))
            .on_drag(
                DraggedProject {
                    daemon: daemon.clone(),
                    id,
                    name: project.name.clone(),
                    grabbed_at: px(0.0),
                },
                move |dragged, offset, _, cx| {
                    let card = cx.new(|_| DraggedProject {
                        grabbed_at: offset.x,
                        ..dragged.clone()
                    });
                    _ = panel.update(cx, |panel, _| panel.card = card.downgrade());
                    card
                },
            )
            .child(row)
            .context_menu(move |menu, _, _| {
                project_menu(menu, &menu_panel, &menu_handle, &menu_projects, index)
            })
            .into_any_element()
    }

    /// Whether this project is the one under the pointer. The card lives as long as its drag.
    fn is_dragged(&self, daemon: &DaemonId, id: ProjectId, cx: &App) -> bool {
        self.card.upgrade().is_some_and(|card| {
            let card = card.read(cx);
            card.id == id && card.daemon == *daemon
        })
    }

    fn open_menu(
        &mut self,
        handle: &Handle,
        projects: &Rc<[ProjectRow]>,
        index: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous_focus = match self.menu.take() {
            Some(open) => open.previous_focus,
            None => window.focused(cx),
        };
        let panel = cx.weak_entity();
        let view = PopupMenu::build(window, cx, |menu, _, _| {
            project_menu(menu, &panel, handle, projects, index)
        });
        view.focus_handle(cx).focus(window, cx);
        let dismissed = cx.subscribe_in(
            &view,
            window,
            |panel, view, _: &DismissEvent, window, cx| {
                let Some(open) = panel.menu.take() else {
                    return;
                };
                // An item may have moved the focus to its question.
                let left_alone = window
                    .focused(cx)
                    .is_none_or(|focused| focused == view.focus_handle(cx));
                if let Some(previous) = open.previous_focus.filter(|_| left_alone) {
                    previous.focus(window, cx);
                }
                cx.notify();
            },
        );
        self.menu = Some(OpenMenu {
            view,
            position,
            previous_focus,
            _dismissed: dismissed,
        });
        cx.notify();
    }

    /// `fills` for the last one, which takes the space left so that projects can be dropped there.
    fn render_daemon(
        &self,
        entry: &DaemonEntry,
        fills: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let handle = self.daemons.handle_for(&entry.id);
        let status = self.daemons.status_for(&entry.id);
        let mut section = div()
            .id(SharedString::from(format!("projects-of-{}", entry.id)))
            .flex_none()
            .flex()
            .flex_col()
            .child(self.render_daemon_header(entry, handle.as_ref(), status.as_ref(), cx));
        if self.collapsed.contains(&entry.id) {
            return section.into_any_element();
        }
        let (active, projects): (_, Rc<[ProjectRow]>) =
            handle.as_ref().map_or_else(Default::default, |handle| {
                handle.read(|m| {
                    let rows: Vec<ProjectRow> = m
                        .projects
                        .iter()
                        .map(|p| ProjectRow {
                            id: p.id,
                            name: p.name.clone(),
                            root: p.root.clone(),
                        })
                        .collect();
                    (m.active_project(), Rc::from(rows))
                })
            });
        let active = active.filter(|_| entry.id == self.daemons.active_id());
        if let Some(notice) =
            self.render_daemon_notice(&entry.id, status.as_ref(), projects.is_empty(), cx)
        {
            section = section.child(notice);
        } else if let Some(handle) = &handle {
            let order: Rc<[ProjectId]> = projects.iter().map(|p| p.id).collect();
            let place = |target: usize| DropPlace {
                daemon: entry.id.clone(),
                handle: handle.clone(),
                order: Rc::clone(&order),
                target,
            };
            let rows = (0..projects.len()).map(|index| {
                let active = active == Some(projects[index].id);
                self.render_project(place(index), &projects, active, cx)
            });
            section = section.child(
                div()
                    .px(px(4.0))
                    .pt(px(2.0))
                    .flex()
                    .flex_col()
                    .children(rows.collect::<Vec<_>>()),
            );
            if fills {
                let end = place(order.len().saturating_sub(1));
                section = section.flex_grow(1.0).child(
                    end.on_space_below(div().id("projects-end"))
                        .mx(px(4.0))
                        .flex_1(),
                );
            }
        }
        section.into_any_element()
    }
}

/// Fills the menu of the project at `index`.
fn project_menu(
    menu: PopupMenu,
    panel: &WeakEntity<ProjectsPanel>,
    handle: &Handle,
    projects: &[ProjectRow],
    index: usize,
) -> PopupMenu {
    let project = &projects[index];
    let id = project.id;
    let ask = |label: &'static str,
               ask: fn(
        &mut ProjectsPanel,
        Handle,
        &ProjectRow,
        &mut Window,
        &mut Context<ProjectsPanel>,
    )| {
        let (panel, handle, project) = (panel.clone(), handle.clone(), project.clone());
        PopupMenuItem::new(label).on_click(move |_, window, cx| {
            _ = panel.update(cx, |panel, cx| {
                ask(panel, handle.clone(), &project, window, cx);
            });
        })
    };
    // The way to move a project without dragging it.
    let shift = |label: &'static str, target: Option<usize>| {
        let handle = handle.clone();
        let order: Vec<ProjectId> = projects.iter().map(|p| p.id).collect();
        PopupMenuItem::new(label)
            .disabled(target.is_none())
            .on_click(move |_, _, _| {
                if let Some(target) = target {
                    move_to(&handle, &order, id, target);
                }
            })
    };
    menu.item(shift("Move up", index.checked_sub(1)))
        .item(shift(
            "Move down",
            Some(index + 1).filter(|below| *below < projects.len()),
        ))
        .separator()
        .item(ask(
            "Close project…",
            |panel, handle, project, window, cx| {
                panel.ask(handle, project, Question::Close, window, cx);
            },
        ))
        .item(ask(
            "Remove from trm…",
            |panel, handle, project, window, cx| {
                panel.ask(handle, project, Question::Remove, window, cx);
            },
        ))
        .separator()
        .item(ask(
            "Save as global template…",
            |panel, handle, project, window, cx| {
                let question = Question::SaveTemplate {
                    scope: WorkbenchScope::Global,
                    include_commands: false,
                };
                panel.ask(handle, project, question, window, cx);
            },
        ))
        .item(ask(
            "Save as project template…",
            |panel, handle, project, window, cx| {
                let question = Question::SaveTemplate {
                    scope: WorkbenchScope::Project(project.id),
                    include_commands: false,
                };
                panel.ask(handle, project, question, window, cx);
            },
        ))
        .separator()
        .item(ask("Move folder to trash…", ProjectsPanel::ask_to_trash).danger())
}

impl ToolPanel for ProjectsPanel {
    fn set_handle(&mut self, handle: Handle) {
        self.handle = handle;
        self.confirm = None;
        self.menu = None;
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

    fn toolbar_buttons(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<Vec<Button>> {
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
        let (apply_template, has_global_template) = self
            .handle
            .read(|m| (m.apply_global_template_on_add, m.global_template.is_some()));
        let question = self
            .confirm
            .as_ref()
            .map(|confirm| self.render_question(confirm, cx));
        let entries = self.daemons.entries();
        let sections: Vec<AnyElement> = entries
            .iter()
            .enumerate()
            .map(|(index, entry)| self.render_daemon(entry, index + 1 == entries.len(), cx))
            .collect();
        let theme = cx.theme();

        div()
            .id("projects-panel")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .when(has_global_template, |this| {
                this.child(
                    div()
                        .flex_none()
                        .px(px(12.0))
                        .py(px(8.0))
                        .border_b_1()
                        .border_color(theme.border)
                        .child(
                            Checkbox::new("projects-apply-template")
                                .label("Apply global template to new projects")
                                .small()
                                .text_xs()
                                .checked(apply_template)
                                .on_change(cx.listener(|panel, checked: &bool, _, cx| {
                                    panel.handle.set_apply_global_template(*checked);
                                    cx.notify();
                                })),
                        ),
                )
            })
            .children(question)
            .child(
                div().flex_1().min_h(px(0.0)).child(
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .children(sections)
                        .overflow_y_scrollbar(),
                ),
            )
            .children(self.menu.as_ref().map(|menu| {
                deferred(
                    anchored()
                        .position(menu.position)
                        .snap_to_window_with_margin(px(8.0))
                        .child(menu.view.clone()),
                )
                .with_priority(POPUP_PRIORITY)
            }))
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{
        Modifiers, MouseButton, TestAppContext, VisualTestContext, point, test::TestWindowExt as _,
    };
    use trm_proto::{ClientMessage, ProjectInfo, ServerMessage};

    use super::*;
    use crate::{
        client::TestDaemon,
        workbench::controls::test_support::{assert_fit, click, is_shown, open_narrow},
    };

    const PROJECT: ProjectId = ProjectId(7);

    /// The panel with one project that has a long name.
    fn open_panel<'a>(
        daemon: &TestDaemon,
        cx: &'a mut TestAppContext,
    ) -> &'a mut VisualTestContext {
        daemon.answer(ServerMessage::ProjectCreated {
            project: ProjectInfo {
                id: PROJECT,
                name: "a-project-with-a-very-long-name-that-does-not-fit".to_owned(),
                root: "/home/u/app".to_owned(),
            },
        });
        let handle = daemon.handle();
        let daemons = DaemonManager::single_for_test(handle.clone());
        open_narrow(daemon, cx, |_, cx| ProjectsPanel::new(handle, daemons, cx)).1
    }

    /// Opens the menu of the project and takes its item number `item`.
    fn choose(cx: &mut VisualTestContext, item: usize) {
        click(cx, ("project", PROJECT.0));
        for _ in 0..item {
            cx.simulate_keystrokes("down");
        }
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
    }

    /// The panel with the projects 1, 2 and 3; the last one is active.
    fn open_with_three<'a>(
        daemon: &TestDaemon,
        cx: &'a mut TestAppContext,
    ) -> (Entity<ProjectsPanel>, &'a mut VisualTestContext) {
        for id in 1..=3 {
            daemon.answer(ServerMessage::ProjectCreated {
                project: ProjectInfo {
                    id: ProjectId(id),
                    name: format!("project-{id}"),
                    root: format!("/home/u/{id}"),
                },
            });
        }
        let handle = daemon.handle();
        let daemons = DaemonManager::single_for_test(handle.clone());
        open_narrow(daemon, cx, |_, cx| ProjectsPanel::new(handle, daemons, cx))
    }

    fn moved(project: u64, before: Option<u64>) -> Option<ClientMessage> {
        Some(ClientMessage::MoveProject {
            project: ProjectId(project),
            before: before.map(ProjectId),
        })
    }

    #[gpui_kit::test]
    fn a_project_is_dragged_to_the_place_of_another(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let (panel, cx) = open_with_three(&daemon, cx);
        for (from, to, request) in [
            (1_u64, 3_u64, moved(1, None)),
            (1, 2, moved(1, Some(3))),
            (3, 1, moved(3, Some(1))),
        ] {
            cx.update(|window, cx| window.drag_to(("project", from), ("project", to), cx));
            cx.run_until_parked();
            assert_eq!(daemon.next_request(), request, "{from} on {to}");
        }
        // Under the last one there is nothing but space, which is the end of the list.
        cx.update(|window, cx| {
            window.render_frame(cx);
            let from = window.find(("project", 1_u64)).bounds().center();
            window.drag(from, point(from.x, px(800.0)), cx);
        });
        cx.run_until_parked();
        assert_eq!(daemon.next_request(), moved(1, None));

        // Dragging the active project is not a click on it.
        assert!(panel.read_with(cx, |panel, _| panel.menu.is_none()));
        assert_eq!(daemon.next_request(), None);
    }

    #[gpui_kit::test]
    fn the_card_exists_only_while_a_project_is_dragged(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let (panel, cx) = open_with_three(&daemon, cx);
        let grabbed = cx.update(|window, cx| {
            window.render_frame(cx);
            window.find(("project", 1_u64)).bounds().center()
        });
        let below = grabbed + point(px(0.0), px(12.0));
        let outside = point(px(5.0), px(1.0));
        let has_card = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| window.render_frame(cx));
            cx.debug_bounds("project-card").is_some()
        };

        cx.simulate_mouse_down(grabbed, MouseButton::Left, Modifiers::default());
        assert!(!has_card(cx));
        cx.simulate_mouse_move(below, MouseButton::Left, Modifiers::default());
        assert!(has_card(cx));
        assert!(panel.read_with(cx, |panel, cx| {
            let daemon = panel.daemons.active_id();
            panel.is_dragged(&daemon, ProjectId(1), cx)
                && !panel.is_dragged(&daemon, ProjectId(2), cx)
        }));

        cx.simulate_mouse_move(outside, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(outside, MouseButton::Left, Modifiers::default());
        assert!(!has_card(cx));
        assert!(panel.read_with(cx, |panel, _| panel.card.upgrade().is_none()));
        assert_eq!(daemon.next_request(), None);
    }

    #[gpui_kit::test]
    fn a_click_selects_a_project_and_opens_the_menu_of_the_selected_one(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let (panel, cx) = open_with_three(&daemon, cx);
        let has_menu = |cx: &mut VisualTestContext| panel.read_with(cx, |p, _| p.menu.is_some());

        click(cx, ("project", 2_u64));
        assert_eq!(
            daemon.handle().read(|m| m.active_project()),
            Some(ProjectId(2))
        );
        assert!(!has_menu(cx));
        while daemon.next_request().is_some() {}

        click(cx, ("project", 2_u64));
        assert!(has_menu(cx));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!has_menu(cx));

        click(cx, ("project", 2_u64));
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert_eq!(daemon.next_request(), moved(2, Some(1)));
        click(cx, ("project", 2_u64));
        cx.simulate_keystrokes("down down enter");
        cx.run_until_parked();
        assert_eq!(daemon.next_request(), moved(2, None));
    }

    #[gpui_kit::test]
    fn a_right_click_opens_the_menu_of_any_project(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let (_, cx) = open_with_three(&daemon, cx);
        cx.update(|window, cx| window.right_click(("project", 1_u64), cx));
        cx.run_until_parked();
        // "Move up" is disabled for the first one.
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert_eq!(daemon.next_request(), moved(1, Some(3)));
        assert_eq!(
            daemon.handle().read(|m| m.active_project()),
            Some(ProjectId(3))
        );
    }

    #[gpui_kit::test]
    fn removing_a_project_is_confirmed_with_the_button_only(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let cx = open_panel(&daemon, cx);

        choose(cx, 2);
        assert!(is_shown(cx, "project-confirm"));
        cx.simulate_keystrokes("enter escape");
        cx.run_until_parked();
        assert!(!is_shown(cx, "project-confirm"));
        assert_eq!(daemon.next_request(), None);

        choose(cx, 2);
        click(cx, "project-confirm");
        assert_eq!(
            daemon.next_request(),
            Some(ClientMessage::RemoveProject { project: PROJECT })
        );
        assert!(!is_shown(cx, "project-confirm"));
    }

    #[gpui_kit::test]
    fn a_folder_is_trashed_only_after_typing_its_name(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let cx = open_panel(&daemon, cx);

        choose(cx, 5);
        cx.simulate_input("ap");
        click(cx, "project-confirm");
        assert_eq!(daemon.next_request(), None);
        cx.simulate_input("p");
        click(cx, "project-confirm");
        assert_eq!(
            daemon.next_request(),
            Some(ClientMessage::RemoveProject { project: PROJECT })
        );
        assert_eq!(
            daemon.next_request(),
            Some(ClientMessage::DeleteProjectFolder { project: PROJECT })
        );
    }

    #[gpui_kit::test]
    fn every_control_fits_in_the_narrowest_dock(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let cx = open_panel(&daemon, cx);
        choose(cx, 5);
        assert_fit(
            cx,
            [
                "project-add".into(),
                ("project", PROJECT.0).into(),
                "project-cancel".into(),
                "project-confirm".into(),
            ],
        );
    }
}
