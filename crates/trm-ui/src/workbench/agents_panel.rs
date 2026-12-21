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
};
use crate::{
    BAR_COLOR, BORDER_COLOR, DANGER_COLOR, FOCUS_COLOR, SIDEBAR_COLOR, TAB_ACTIVE_COLOR,
    TEXT_COLOR, TEXT_MUTED, TEXT_PRIMARY, client::Handle, status_dot,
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
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(status_dot(card.status))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(12.0))
                            .text_color(rgb(TEXT_PRIMARY))
                            .child(status_text),
                    )
                    .child(close_btn);

                let body = match &card.status_line {
                    Some(sl) => status_line_view(sl),
                    None => div()
                        .pl(px(14.0))
                        .text_size(px(11.0))
                        .text_color(rgb(TEXT_MUTED))
                        .child("Waiting for status line…"),
                };

                div()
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
                    .gap(px(5.0))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                            this.handle.focus(session);
                            cx.notify();
                        }),
                    )
                    .child(header)
                    .child(body)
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

fn status_line_view(sl: &AgentStatusLine) -> Div {
    let mut row1 = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .text_size(px(11.0))
        .overflow_hidden();

    if let Some(model) = &sl.model {
        row1 = row1.child(
            div()
                .flex_none()
                .text_color(rgb(0xb374e0))
                .child(model.clone()),
        );
    }

    if let Some(effort) = &sl.effort {
        row1 = row1.child(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(3.0))
                .child(
                    div()
                        .size(px(6.0))
                        .rounded(px(3.0))
                        .bg(rgb(effort_color(effort))),
                )
                .child(div().text_color(rgb(TEXT_COLOR)).child(effort.clone())),
        );
    }

    if let Some(pct) = sl.context_pct {
        row1 = row1.child(
            div()
                .flex_none()
                .text_color(rgb(ctx_color(pct)))
                .child(format!("{pct}%")),
        );
    }

    if let Some(mode) = &sl.cycle_mode {
        let color = if mode == "plan" { 0x4caf50 } else { 0xb374e0 };
        row1 = row1.child(
            div()
                .flex_none()
                .px(px(4.0))
                .rounded(px(3.0))
                .bg(rgb(SIDEBAR_COLOR))
                .text_size(px(10.0))
                .text_color(rgb(color))
                .child(mode.clone()),
        );
    }

    let mut row2 = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(5.0))
        .text_size(px(11.0))
        .overflow_hidden();

    if let Some(repo) = &sl.repo {
        row2 = row2.child(div().flex_none().text_color(rgb(0x4ec9b0)).child(repo.clone()));
    }
    if let Some(wt) = &sl.worktree {
        row2 = row2
            .child(div().flex_none().text_color(rgb(BORDER_COLOR)).child("·"))
            .child(div().flex_none().text_color(rgb(0xb374e0)).child(wt.clone()));
    }
    if let Some(branch) = &sl.branch {
        let mut branch_el = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .child(div().text_color(rgb(0x4caf50)).child(branch.clone()));
        if sl.dirty {
            branch_el = branch_el.child(div().text_color(rgb(0xe0b84c)).child("*"));
        }
        row2 = row2
            .child(div().flex_none().text_color(rgb(BORDER_COLOR)).child("·"))
            .child(branch_el);
    }

    if sl.has_upstream {
        let mut sync = String::new();
        if let Some(a) = sl.ahead {
            sync.push_str(&format!("↑{a}"));
        }
        if let Some(b) = sl.behind {
            if !sync.is_empty() {
                sync.push(' ');
            }
            sync.push_str(&format!("↓{b}"));
        }
        if !sync.is_empty() {
            row2 = row2.child(div().flex_none().text_color(rgb(0x6aa3e8)).child(sync));
        }
    } else if sl.branch.is_some() {
        row2 = row2.child(div().flex_none().text_color(rgb(0xe05252)).child("⊘"));
    }

    if sl.stash > 0 {
        row2 = row2.child(
            div()
                .flex_none()
                .text_color(rgb(0xe0b84c))
                .child(format!("stash:{}", sl.stash)),
        );
    }

    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .pl(px(14.0))
        .child(row1)
        .child(row2)
}
