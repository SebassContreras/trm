//! Behaviour every tool panel shares in the workbench.
//!
//! A panel implements [`ToolPanel`] and joins the list built in `create_workbench`. Registering,
//! opening, closing and following the active daemon then come from the blanket implementation of
//! [`ToolPanelView`], so there is no per-panel case to write or forget.

use std::sync::Arc;

use gpui_kit::{
    App, Entity, Window,
    component::dock::{BasePanelView, DockArea, Panel, panel_handle},
};

use crate::client::Handle;

/// A dockable tool panel.
pub trait ToolPanel: Panel {
    /// Points the panel at the active daemon. Required, so that a new panel cannot silently keep
    /// showing the previous one.
    fn set_handle(&mut self, handle: Handle);
}

/// Type-erased [`ToolPanel`] entity, so the workbench can hold all of them in one list.
pub trait ToolPanelView {
    fn name(&self, cx: &App) -> &'static str;
    fn dock_view(&self) -> Arc<dyn BasePanelView>;
    /// Takes the panel out of `area`; does nothing if it is not placed there.
    fn close(&self, area: &Entity<DockArea>, window: &mut Window, cx: &mut App);
    fn set_handle(&self, handle: Handle, cx: &mut App);
}

impl<P: ToolPanel> ToolPanelView for Entity<P> {
    fn name(&self, cx: &App) -> &'static str {
        self.read(cx).panel_name()
    }

    fn dock_view(&self) -> Arc<dyn BasePanelView> {
        panel_handle(self.clone())
    }

    fn close(&self, area: &Entity<DockArea>, window: &mut Window, cx: &mut App) {
        area.update(cx, |area, cx| area.remove_panel(self.clone(), window, cx));
    }

    fn set_handle(&self, handle: Handle, cx: &mut App) {
        self.update(cx, |panel, cx| {
            panel.set_handle(handle);
            cx.notify();
        });
    }
}
