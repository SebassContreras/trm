//! Modal floating panel shared by the whole window, built on the `gpui-component` dialog.
//!
//! Any view can open one with its own content entity. The dialog layer lives in the window root,
//! so the panel is centred over the workbench instead of growing inside a dock. It traps focus,
//! closes on Esc, on the close button or on a click outside, and gives focus back on closing.

use std::cell::Cell;

use gpui_kit::{
    App, Entity, FocusHandle, Render, SharedString, Window,
    component::WindowExt as _,
    prelude::{ParentElement as _, Styled as _},
    px,
};

use crate::FONT_FAMILY;

pub struct FloatingPanel {
    title: SharedString,
    width: f32,
}

impl FloatingPanel {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            width: 560.0,
        }
    }

    /// Opens the panel around `content` with the keyboard on `initial_focus`. The content closes
    /// it with `window.close_dialog(cx)`.
    pub fn open<V: Render>(
        self,
        content: Entity<V>,
        initial_focus: FocusHandle,
        window: &mut Window,
        cx: &mut App,
    ) {
        let needs_focus = Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            // The builder runs on every rebuild; focus must move only once.
            if needs_focus.replace(false) {
                initial_focus.focus(window, cx);
            }
            dialog
                .title(self.title.clone())
                .w(px(self.width))
                .font_family(FONT_FAMILY)
                // Enter belongs to the content, which decides when it is done.
                .on_ok(|_, _, _| false)
                .child(content.clone())
        });
    }
}
