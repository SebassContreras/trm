//! Dockable Agents panel: collapsible disclosure cards for the agents
//! (`claude`, `agy`) of the active tab only.

use std::collections::HashSet;

use gpui_kit::{
    App, Context, Div, EventEmitter, FocusHandle, Focusable, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, Render, Window,
    component::dock::{BasePanel, Panel, PanelEvent},
    div,
    prelude::{
        InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _, Styled as _,
    },
    px, rgb,
};
use trm_proto::SessionId;

use super::{
    cards::{agent_label, cards_for_tab, status_label},
    catalogue::AGENTS_PANEL_NAME,
    small_button,
};
use crate::{
    BAR_COLOR, BORDER_COLOR, DANGER_COLOR, FOCUS_COLOR, FONT_FAMILY, SIDEBAR_COLOR,
    TAB_ACTIVE_COLOR, TEXT_COLOR, TEXT_PRIMARY, client::Handle, status_dot,
};

pub struct AgentsPanel {
    handle: Handle,
    focus: FocusHandle,
    expanded: HashSet<SessionId>,
}

impl AgentsPanel {
    pub fn new(handle: Handle, cx: &mut Context<Self>) -> Self {
        Self {
            handle,
            focus: cx.focus_handle(),
            expanded: HashSet::new(),
        }
    }

    pub fn has_expanded(&self) -> bool {
        !self.expanded.is_empty()
    }

    fn toggle_card(&mut self, session: SessionId) {
        if !self.expanded.remove(&session) {
            self.expanded.insert(session);
        }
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
        let (cards, focused_session) = self
            .handle
            .read(|m| (cards_for_tab(m), m.focused));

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
                let is_expanded = self.expanded.contains(&session);
                let is_focused = focused_session == Some(session);
                let chevron = if is_expanded { "▾" } else { "▸" };
                let kind_name = agent_label(card.agent);
                let status_text = status_label(card.status);

                let chevron_btn = div()
                    .id(("agent-chevron", session.0))
                    .flex_none()
                    .size(px(24.0))
                    .rounded(px(4.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.0))
                    .text_color(rgb(TEXT_PRIMARY))
                    .hover(|d| d.bg(rgb(BAR_COLOR)))
                    .focus(|d| d.border_1().border_color(rgb(FOCUS_COLOR)))
                    .cursor_pointer()
                    .child(chevron)
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _window, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            cx.stop_propagation();
                            this.toggle_card(session);
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                            cx.stop_propagation();
                            this.toggle_card(session);
                            cx.notify();
                        }),
                    );

                let header = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(chevron_btn)
                    .child(status_dot(card.status))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(12.0))
                            .text_color(rgb(TEXT_PRIMARY))
                            .child(format!("{kind_name} · {}", card.pane_name)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11.0))
                            .text_color(rgb(TEXT_COLOR))
                            .child(status_text),
                    );

                let mut card_box = div()
                    .flex_none()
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
                    .gap(px(6.0))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                            this.handle.focus(session);
                            cx.notify();
                        }),
                    )
                    .child(header);

                if is_expanded {
                    let tail = if card.tail_lines.is_empty() {
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(TEXT_COLOR))
                            .child("(no output yet)")
                    } else {
                        div()
                            .p(px(6.0))
                            .rounded(px(3.0))
                            .bg(rgb(SIDEBAR_COLOR))
                            .font_family(FONT_FAMILY)
                            .text_size(px(11.0))
                            .text_color(rgb(0xcccccc))
                            .flex()
                            .flex_col()
                            .children(card.tail_lines.into_iter().map(|line| {
                                div().overflow_hidden().whitespace_nowrap().child(line)
                            }))
                    };

                    card_box = card_box
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(rgb(TEXT_COLOR))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .child(card.cwd),
                        )
                        .child(tail)
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .justify_end()
                                .gap(px(6.0))
                                .child(small_button("Focus").on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                        cx.stop_propagation();
                                        this.handle.focus(session);
                                        cx.notify();
                                    }),
                                ))
                                .child(
                                    div()
                                        .flex_none()
                                        .px(px(6.0))
                                        .h(px(20.0))
                                        .flex()
                                        .items_center()
                                        .text_size(px(11.0))
                                        .text_color(rgb(0xffffff))
                                        .bg(rgb(DANGER_COLOR))
                                        .cursor_pointer()
                                        .child("Close")
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(
                                                move |this, _: &MouseDownEvent, _window, cx| {
                                                    cx.stop_propagation();
                                                    this.handle.kill_session(session);
                                                    cx.notify();
                                                },
                                            ),
                                        ),
                                ),
                        );
                }

                card_box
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
