//! Dockable Projects panel for the workbench left dock (movable to right/bottom).

use gpui_kit::{
    App, Context, Div, EventEmitter, FocusHandle, Focusable, IntoElement, MouseButton,
    MouseDownEvent, Render, Window,
    component::{
        IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        dock::{BasePanel, Panel, PanelEvent},
    },
    div,
    prelude::{InteractiveElement as _, ParentElement as _, Styled as _},
    px, rgb,
};
use trm_proto::ProjectId;

use super::catalogue::PROJECTS_PANEL_NAME;
use crate::{
    SIDEBAR_COLOR, TAB_ACTIVE_COLOR, TEXT_COLOR, TEXT_PRIMARY, client::Handle,
    pick_project_folder_with_handle, status_dot,
};

pub struct ProjectsPanel {
    handle: Handle,
    focus: FocusHandle,
}

impl ProjectsPanel {
    pub fn new(handle: Handle, cx: &mut Context<Self>) -> Self {
        Self {
            handle,
            focus: cx.focus_handle(),
        }
    }

    fn project_choices(&self) -> Vec<(ProjectId, String)> {
        self.handle.read(|m| {
            m.projects
                .iter()
                .map(|p| (p.id, p.name.clone()))
                .collect()
        })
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
                .map(|(id, name)| {
                    let active = active_project == Some(id);
                    let states = self.handle.read(|m| m.project_states(id));
                    let dots = div()
                        .flex_none()
                        .flex()
                        .flex_row()
                        .gap(px(4.0))
                        .pl(px(8.0))
                        .children(states.into_iter().map(status_dot));
                    div()
                        .flex_none()
                        .h(px(28.0))
                        .px(px(12.0))
                        .flex()
                        .items_center()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(13.0))
                        .text_color(rgb(if active { TEXT_PRIMARY } else { TEXT_COLOR }))
                        .bg(rgb(if active {
                            TAB_ACTIVE_COLOR
                        } else {
                            SIDEBAR_COLOR
                        }))
                        .cursor_pointer()
                        .child(div().flex_1().min_w(px(0.0)).overflow_hidden().child(name))
                        .child(dots)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                this.handle.select_project(id);
                                cx.notify();
                            }),
                        )
                })
                .collect()
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(SIDEBAR_COLOR))
            .children(body)
    }
}
