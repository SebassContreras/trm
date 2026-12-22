//! Dockable Agents panel: compact cards for the agents (`claude`, `agy`)
//! running in the active tab, showing their live status and status-line telemetry.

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
use trm_proto::AgentStatusLine;

use super::{
    cards::{cards_for_tab, status_label},
    catalogue::AGENTS_PANEL_NAME,
    git_strip::render_git_strip_wrapped,
};
use crate::{
    BAR_COLOR, BORDER_COLOR, DANGER_COLOR, FOCUS_COLOR, SIDEBAR_COLOR, TAB_ACTIVE_COLOR,
    TEXT_COLOR, TEXT_PRIMARY, client::Handle, status_dot,
};

pub struct AgentsPanel {
    handle: Handle,
    focus: FocusHandle,
}

impl AgentsPanel {
    pub fn new(handle: Handle, cx: &mut Context<Self>) -> Self {
        Self {
            handle,
            focus: cx.focus_handle(),
        }
    }

    pub fn has_expanded(&self) -> bool {
        false
    }
}

impl BasePanel for AgentsPanel {
    fn panel_name(&self) -> &'static str {
        AGENTS_PANEL_NAME
    }

    fn closable(&self, _: &App) -> bool {
        true
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for AgentsPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Agents"
    }
}

impl EventEmitter<PanelEvent> for AgentsPanel {}

impl Focusable for AgentsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for AgentsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (cards, focused_session) = self.handle.read(|m| (cards_for_tab(m), m.focused));

        if cards.is_empty() {
            return div()
                .id("agents-panel")
                .track_focus(&self.focus)
                .size_full()
                .bg(rgb(SIDEBAR_COLOR))
                .px(px(12.0))
                .py(px(16.0))
                .text_size(px(12.0))
                .text_color(rgb(TEXT_COLOR))
                .child("No agents running in the active tab.");
        }

        let card_divs: Vec<Div> = cards
            .into_iter()
            .map(|card| {
                let session = card.session;
                let is_focused = focused_session == Some(session);
                let status_text = status_label(card.status);

                let close_btn = div()
                    .id(("agent-close", session.0))
                    .flex_none()
                    .size(px(20.0))
                    .rounded(px(3.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(14.0))
                    .text_color(rgb(DANGER_COLOR))
                    .hover(|d| d.bg(rgb(DANGER_COLOR)).text_color(rgb(0xffffff)))
                    .cursor_pointer()
                    .child("×")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                            cx.stop_propagation();
                            this.handle.kill_session(session);
                            cx.notify();
                        }),
                    );

                let header = div()
                    .min_w(px(0.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(status_dot(card.status))
                            .child(
                                div()
                                    .min_w(px(0.0))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_size(px(12.0))
                                    .text_color(rgb(TEXT_PRIMARY))
                                    .child(status_text),
                            ),
                    )
                    .child(close_btn);

                let status_row = card.status_line.as_ref().and_then(status_badges_row);

                let git_row = card.git.as_ref().map(|info| {
                    div()
                        .pt(px(5.0))
                        .pl(px(14.0))
                        .min_w(px(0.0))
                        .child(render_git_strip_wrapped(info))
                });

                div()
                    .flex_none()
                    .min_w(px(0.0))
                    .mx(px(8.0))
                    .my(px(4.0))
                    .p(px(8.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(rgb(if is_focused {
                        FOCUS_COLOR
                    } else {
                        BORDER_COLOR
                    }))
                    .bg(rgb(if is_focused {
                        TAB_ACTIVE_COLOR
                    } else {
                        BAR_COLOR
                    }))
                    .flex()
                    .flex_col()
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                            this.handle.focus(session);
                            cx.notify();
                        }),
                    )
                    .child(header)
                    .children(status_row)
                    .children(git_row)
            })
            .collect();

        div()
            .id("agents-panel")
            .track_focus(&self.focus)
            .size_full()
            .overflow_y_scroll()
            .bg(rgb(SIDEBAR_COLOR))
            .py(px(4.0))
            .flex()
            .flex_col()
            .children(card_divs)
    }
}

fn effort_color(effort: &str) -> u32 {
    match effort {
        "low" => 0x4caf50,
        "medium" => 0xe0b84c,
        "high" => 0xe88940,
        "xhigh" => 0xe05252,
        "max" => 0xb374e0,
        _ => TEXT_COLOR,
    }
}

fn ctx_color(pct: u8) -> u32 {
    if pct >= 80 {
        0xe05252
    } else if pct >= 50 {
        0xe0b84c
    } else {
        0x4caf50
    }
}

fn status_badge(color: u32) -> Div {
    div()
        .flex_none()
        .max_w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .whitespace_nowrap()
        .h(px(16.0))
        .px(px(5.0))
        .rounded(px(3.0))
        .bg(rgb(SIDEBAR_COLOR))
        .border_1()
        .border_color(rgb(BORDER_COLOR))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .text_size(px(10.0))
        .text_color(rgb(color))
}

fn status_badges_row(sl: &AgentStatusLine) -> Option<Div> {
    if sl.model.is_none()
        && sl.effort.is_none()
        && sl.context_pct.is_none()
        && sl.cycle_mode.is_none()
    {
        return None;
    }

    let mut row = div()
        .pt(px(5.0))
        .pl(px(14.0))
        .min_w(px(0.0))
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(5.0));

    if let Some(model) = &sl.model {
        row = row.child(status_badge(0xb374e0).child(model.clone()));
    }

    if let Some(effort) = &sl.effort {
        let color = effort_color(effort);
        row = row.child(
            status_badge(color)
                .child(
                    div()
                        .flex_none()
                        .size(px(6.0))
                        .rounded(px(3.0))
                        .bg(rgb(color)),
                )
                .child(effort.clone()),
        );
    }

    if let Some(pct) = sl.context_pct {
        row = row.child(status_badge(ctx_color(pct)).child(format!("{pct}%")));
    }

    if let Some(mode) = &sl.cycle_mode {
        let color = if mode == "plan" { 0x4caf50 } else { 0xb374e0 };
        row = row.child(status_badge(color).child(mode.clone()));
    }

    Some(row)
}
