//! Dockable Settings panel: workbench layout persistence, time zone, and shortcuts.

use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    App, Context, Div, EventEmitter, FocusHandle, Focusable, IntoElement, Render, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Icon,
        dock::{BasePanel, Panel, PanelEvent},
        kbd::Kbd,
        scroll::ScrollableElement as _,
    },
    div,
    prelude::{ParentElement as _, Styled as _},
    px,
};
use trm_proto::WorkbenchScope;

use super::{
    catalogue::SETTINGS_PANEL_NAME,
    controls::{panel_root, section_heading, text_button},
    tool_panel::ToolPanel,
};
use crate::{
    client::Handle,
    keymap::{Action, Keymap},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsAction {
    ResetToDefault,
    ChangeTimezone,
}

pub struct SettingsPanel {
    handle: Handle,
    focus: FocusHandle,
    keymap: Keymap,
    pending_action: Rc<Cell<Option<SettingsAction>>>,
}

impl SettingsPanel {
    pub fn new(
        handle: Handle,
        keymap: Keymap,
        pending_action: Rc<Cell<Option<SettingsAction>>>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            handle,
            focus: cx.focus_handle(),
            keymap,
            pending_action,
        }
    }
}

impl ToolPanel for SettingsPanel {
    fn set_handle(&mut self, handle: Handle) {
        self.handle = handle;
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

/// A setting with its control beside it, or under it in a narrow dock.
fn setting(text: String) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(div().max_w_full().child(text))
}

impl Render for SettingsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (active_project, timezone, global_template_tabs) = self.handle.read(|m| {
            (
                m.active_project(),
                m.timezone.clone(),
                m.global_template.as_ref().map(|t| t.tabs.len()),
            )
        });
        let request = |action: SettingsAction| {
            cx.listener(move |this, _, _, cx| {
                this.pending_action.set(Some(action));
                cx.notify();
            })
        };
        let layout = setting("Saved automatically and shared by all projects".to_owned()).child(
            text_button("settings-reset-layout", "Reset to default")
                .icon(Icon::new(IconName::RotateCw))
                .on_click(request(SettingsAction::ResetToDefault)),
        );
        let time_zone = setting(format!(
            "Schedule time zone: {}",
            timezone.as_deref().unwrap_or("…")
        ))
        .child(
            text_button("settings-timezone", "Change…")
                .on_click(request(SettingsAction::ChangeTimezone)),
        );
        let template = setting(match global_template_tabs {
            Some(n) => format!("Global template: {n} tab(s)"),
            None => "Global template: none saved".to_owned(),
        })
        .children(
            active_project
                .filter(|_| global_template_tabs.is_some())
                .map(|project| {
                    text_button("settings-apply-template", "Apply to active project").on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.handle.apply_template(project, WorkbenchScope::Global);
                            cx.notify();
                        }),
                    )
                }),
        );
        let shortcuts = Action::ALL.into_iter().map(|action| {
            let chord = self.keymap.chord_of(action).map(|c| c.describe());
            div()
                .flex_none()
                .min_h(px(24.0))
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(div().flex_1().min_w(px(0.0)).child(action.label()))
                .child(match chord {
                    Some(chord) => Kbd::label(chord).flex_none().into_any_element(),
                    None => div()
                        .text_color(cx.theme().muted_foreground)
                        .child("Not set")
                        .into_any_element(),
                })
        });

        panel_root("settings-panel", &self.focus, cx).child(
            div()
                .size_full()
                .px(px(12.0))
                .pb(px(12.0))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .text_xs()
                .child(section_heading("Workbench layout", cx))
                .child(layout)
                .child(section_heading("Preferences", cx))
                .child(time_zone)
                .child(section_heading("Workspace templates", cx))
                .child(template)
                .child(section_heading("Keyboard shortcuts (read-only)", cx))
                .children(shortcuts)
                .overflow_y_scrollbar(),
        )
    }
}
