//! Moving a project in the Projects panel: the card under the pointer and where it lands.

use std::{cmp::Ordering, rc::Rc};

use gpui_kit::{
    Context, Div, IntoElement, Pixels, Render, Stateful, Window,
    component::ActiveTheme as _,
    div,
    prelude::{InteractiveElement as _, ParentElement as _, Styled as _},
    px,
};
use trm_proto::ProjectId;

use crate::{client::Handle, daemons::DaemonId};

/// A project being dragged. As a view it is the card that follows the pointer.
#[derive(Clone, PartialEq)]
pub struct DraggedProject {
    pub daemon: DaemonId,
    pub id: ProjectId,
    pub name: String,
    /// How far from the left edge of the row it was grabbed: the card reaches at least there.
    pub grabbed_at: Pixels,
}

impl Render for DraggedProject {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .debug_selector(|| "project-card".to_owned())
            .w((self.grabbed_at + px(24.0)).max(px(180.0)))
            .px(px(10.0))
            .py(px(6.0))
            .rounded(theme.radius)
            .bg(theme.secondary)
            .border_1()
            .border_color(theme.ring)
            .shadow_md()
            // The line that shows where it goes is under it.
            .opacity(0.9)
            .font_family(theme.font_family.clone())
            .text_sm()
            .text_color(theme.foreground)
            .child(div().w_full().truncate().child(self.name.clone()))
    }
}

/// The side of a row where a project dropped on it goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Landing {
    Above,
    Below,
}

/// Where `project` lands if dropped on the row `target`, which is the place it takes. `None` if
/// it is already there or not in the list.
pub fn landing(order: &[ProjectId], project: ProjectId, target: usize) -> Option<Landing> {
    let from = order.iter().position(|id| *id == project)?;
    match target.cmp(&from) {
        Ordering::Less => Some(Landing::Above),
        Ordering::Greater => Some(Landing::Below),
        Ordering::Equal => None,
    }
}

/// A place of the list of one daemon where its projects can be dropped.
#[derive(Clone)]
pub struct DropPlace {
    pub daemon: DaemonId,
    pub handle: Handle,
    pub order: Rc<[ProjectId]>,
    /// The row whose place the project takes.
    pub target: usize,
}

impl DropPlace {
    /// Where a project goes; those of other daemons go nowhere.
    fn landing(&self, dragged: &DraggedProject) -> Option<Landing> {
        (dragged.daemon == self.daemon)
            .then(|| landing(&self.order, dragged.id, self.target))
            .flatten()
    }

    fn on(
        self,
        element: Stateful<Div>,
        line: impl Fn(Landing) -> Landing + 'static,
    ) -> Stateful<Div> {
        let shown = self.clone();
        element
            .drag_over::<DraggedProject>(move |style, dragged, _, cx| {
                match shown.landing(dragged).map(&line) {
                    Some(Landing::Above) => style.border_t_2().border_color(cx.theme().ring),
                    Some(Landing::Below) => style.border_b_2().border_color(cx.theme().ring),
                    None => style,
                }
            })
            .on_drop(move |dragged: &DraggedProject, _, _| {
                if dragged.daemon == self.daemon {
                    move_to(&self.handle, &self.order, dragged.id, self.target);
                }
            })
    }

    /// Lets projects be dropped on the row of this place, with a line on the side they go to.
    pub fn on_row(self, row: Stateful<Div>) -> Stateful<Div> {
        self.on(row, |landing| landing)
    }

    /// Lets projects be dropped on the space under the list, with the line at its end.
    pub fn on_space_below(self, space: Stateful<Div>) -> Stateful<Div> {
        self.on(space, |_| Landing::Above)
    }
}

/// Moves `project` to the place of the row `target`.
pub fn move_to(handle: &Handle, order: &[ProjectId], project: ProjectId, target: usize) {
    let before = match landing(order, project, target) {
        Some(Landing::Above) => order.get(target),
        Some(Landing::Below) => order.get(target + 1),
        None => return,
    };
    handle.move_project(project, before.copied());
}
