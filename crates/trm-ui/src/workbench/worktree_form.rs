//! Floating form that asks for the name of a new git worktree.

use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, IntoElement, Render, Subscription,
    Window,
    component::{
        ActiveTheme as _, Disableable as _, WindowExt as _,
        button::ButtonVariants as _,
        input::{Input, InputEvent, InputState},
    },
    div,
    prelude::{ParentElement as _, Styled as _},
    px,
};
use trm_proto::ProjectId;

use super::{
    controls::{button_row, text_button},
    floating_panel::FloatingPanel,
};
use crate::client::Handle;

/// Opens the form over the window; the worktree is created in `project`.
pub fn open(handle: Handle, project: ProjectId, window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| WorktreeForm::new(handle, project, window, cx));
    let focus = form.read(cx).name.read(cx).focus_handle(cx);
    FloatingPanel::new("New worktree").open(form, focus, window, cx);
}

struct WorktreeForm {
    handle: Handle,
    project: ProjectId,
    name: Entity<InputState>,
    _name_events: Subscription,
}

impl WorktreeForm {
    fn new(
        handle: Handle,
        project: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("feat/my-task"));
        let events =
            cx.subscribe_in(
                &name,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.create(window, cx),
                    InputEvent::Change => cx.notify(),
                    InputEvent::Focus | InputEvent::Blur => {}
                },
            );
        Self {
            handle,
            project,
            name,
            _name_events: events,
        }
    }

    fn typed(&self, cx: &App) -> String {
        self.name.read(cx).value().trim().to_owned()
    }

    fn create(&self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.typed(cx);
        if !name.is_empty() {
            self.handle.create_worktree(self.project, name);
            window.close_dialog(cx);
        }
    }
}

impl Render for WorktreeForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .text_sm()
            .child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child("Name of the branch and its folder. The next panes open in it."),
            )
            .child(Input::new(&self.name).aria_label("Worktree name"))
            .child(
                button_row()
                    .child(
                        text_button("worktree-cancel", "Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        text_button("worktree-create", "Create worktree")
                            .primary()
                            .disabled(self.typed(cx).is_empty())
                            .on_click(cx.listener(|this, _, window, cx| this.create(window, cx))),
                    ),
            )
    }
}
