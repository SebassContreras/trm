//! Dockable Settings panel: workbench layout persistence, time zone, and shortcuts.

use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    App, Context, Div, EventEmitter, FocusHandle, Focusable, IntoElement, MouseButton,
    MouseDownEvent, Render, Window,
    component::dock::{BasePanel, Panel, PanelEvent},
    div,
    prelude::{
        InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _, Styled as _,
    },
    px, rgb,
};
use trm_proto::WorkbenchScope;

use super::{catalogue::SETTINGS_PANEL_NAME, small_button};
use crate::{
    BAR_COLOR, BORDER_COLOR, DIVIDER_COLOR, FOCUS_COLOR, SIDEBAR_COLOR, TEXT_COLOR, TEXT_MUTED,
    TEXT_PRIMARY,
    client::Handle,
    keymap::{Action, Keymap},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsAction {
    SaveGlobal,
    SaveProject,
    ResetToDefault,
    ChangeTimezone,
}

pub struct SettingsPanel {
    handle: Handle,
    focus: FocusHandle,
    keymap: Keymap,
    layout_dirty: Rc<Cell<bool>>,
    pending_action: Rc<Cell<Option<SettingsAction>>>,
}

impl SettingsPanel {
    pub fn new(
        handle: Handle,
        keymap: Keymap,
        layout_dirty: Rc<Cell<bool>>,
        pending_action: Rc<Cell<Option<SettingsAction>>>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            handle,
            focus: cx.focus_handle(),
            keymap,
            layout_dirty,
            pending_action,
        }
    }
}

impl BasePanel for SettingsPanel {
    fn panel_name(&self) -> &'static str {
        SETTINGS_PANEL_NAME
    }

    fn closable(&self, _: &App) -> bool {
        true
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for SettingsPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Settings"
    }
}

impl EventEmitter<PanelEvent> for SettingsPanel {}

impl Focusable for SettingsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for SettingsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (active_project, timezone, has_project_override, global_template_tabs) =
            self.handle.read(|m| {
                let proj = m.active_project();
                let has_override = proj
                    .and_then(|id| m.workbench_projects.get(&id))
                    .is_some_and(Option::is_some);
                let tmpl_tabs = m.global_template.as_ref().map(|t| t.tabs.len());
                (proj, m.timezone.clone(), has_override, tmpl_tabs)
            });
        let unsaved = self.layout_dirty.get();

        let heading = |text: &'static str| {
            div()
                .flex_none()
                .pt(px(12.0))
                .pb(px(4.0))
                .text_size(px(11.0))
                .text_color(rgb(FOCUS_COLOR))
                .child(text)
        };

        let action_btn = |label: &'static str, enabled: bool, action: SettingsAction| {
            let mut btn = div()
                .flex_none()
                .h(px(26.0))
                .px(px(10.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(rgb(BORDER_COLOR))
                .bg(rgb(if enabled { BAR_COLOR } else { SIDEBAR_COLOR }))
                .flex()
                .items_center()
                .text_size(px(11.0))
                .text_color(rgb(if enabled { TEXT_PRIMARY } else { TEXT_MUTED }))
                .child(label);
            if enabled {
                btn = btn
                    .hover(|d| d.bg(rgb(DIVIDER_COLOR)))
                    .cursor_pointer()
                    .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                        this.pending_action.set(Some(action));
                        cx.notify();
                    }),
                );
            }
            btn
        };

        let layout_scope_note = match (active_project, has_project_override) {
            (Some(_), true) => "Active layout: project override",
            _ => "Active layout: global default",
        };

        let shortcut_rows: Vec<Div> = Action::ALL
            .into_iter()
            .map(|action| {
                let chord = self
                    .keymap
                    .chord_of(action)
                    .map(|c| c.describe())
                    .unwrap_or_else(|| "—".to_owned());
                div()
                    .flex_none()
                    .h(px(22.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .text_size(px(11.0))
                    .child(div().text_color(rgb(TEXT_PRIMARY)).child(action.label()))
                    .child(div().text_color(rgb(TEXT_COLOR)).child(chord))
            })
            .collect();

        let _ = WorkbenchScope::Global;

        div()
            .id("settings-panel")
            .track_focus(&self.focus)
            .size_full()
            .overflow_y_scroll()
            .bg(rgb(SIDEBAR_COLOR))
            .px(px(12.0))
            .py(px(8.0))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(heading("WORKBENCH LAYOUT"))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(TEXT_COLOR))
                            .child(layout_scope_note),
                    )
                    .children(unsaved.then(|| {
                        div()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(3.0))
                            .bg(rgb(BAR_COLOR))
                            .text_size(px(10.0))
                            .text_color(rgb(0xe5a50a))
                            .child("Unsaved changes")
                    })),
            )
            .child(
                div()
                    .pt(px(4.0))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(6.0))
                    .child(action_btn(
                        "Save as global default",
                        true,
                        SettingsAction::SaveGlobal,
                    ))
                    .child(action_btn(
                        "Save for this project",
                        active_project.is_some(),
                        SettingsAction::SaveProject,
                    ))
                    .child(action_btn(
                        "Reset to default",
                        true,
                        SettingsAction::ResetToDefault,
                    )),
            )
            .child(heading("PREFERENCES"))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .py(px(4.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(rgb(TEXT_PRIMARY))
                            .child(format!(
                                "Schedule time zone: {}",
                                timezone.as_deref().unwrap_or("…")
                            )),
                    )
                    .child(small_button("Change…").on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                            this.pending_action.set(Some(SettingsAction::ChangeTimezone));
                            cx.notify();
                        }),
                    )),
            )
            .child(heading("WORKSPACE TEMPLATES"))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .py(px(4.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(rgb(TEXT_PRIMARY))
                            .child(match global_template_tabs {
                                Some(n) => format!("Global template: {n} tab(s)"),
                                None => "Global template: none saved".to_owned(),
                            }),
                    )
                    .children(
                        active_project
                            .filter(|_| global_template_tabs.is_some())
                            .map(|project| {
                                small_button("Apply to active project").on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                        this.handle.apply_template(project, WorkbenchScope::Global);
                                        cx.notify();
                                    }),
                                )
                            }),
                    ),
            )
            .child(heading("KEYBOARD SHORTCUTS (READ-ONLY)"))
            .children(shortcut_rows)
    }
}
