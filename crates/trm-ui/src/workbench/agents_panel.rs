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

                let cycle_mode = card
                    .status_line
                    .as_ref()
                    .and_then(|sl| sl.cycle_mode.as_deref());
                let surface = card_surface(cycle_mode, is_focused);

                div()
                    .flex_none()
                    .min_w(px(0.0))
                    .mx(px(8.0))
                    .my(px(4.0))
                    .p(px(8.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(rgb(surface.border))
                    .bg(rgb(surface.bg))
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CardSurface {
    bg: u32,
    border: u32,
}

/// Returns the card background and border colors for an agent's active `cycle_mode`.
/// Colors are shared across `claude` and `agy`, staying low-saturation and dark-zinc based
/// so they harmonize with `trm` and keep WCAG AA contrast (>= 4.5:1) against `TEXT_PRIMARY`,
/// `TEXT_COLOR`, and `TEXT_MUTED`.
fn card_surface(cycle_mode: Option<&str>, is_focused: bool) -> CardSurface {
    match cycle_mode {
        Some("plan") => CardSurface {
            bg: if is_focused { 0x1b283b } else { 0x172130 },
            border: if is_focused { FOCUS_COLOR } else { 0x294163 },
        },
        Some("accept-edits") => CardSurface {
            bg: if is_focused { 0x1d2e25 } else { 0x18251e },
            border: if is_focused { 0x3d7a58 } else { 0x2c4b39 },
        },
        Some("auto") => CardSurface {
            bg: if is_focused { 0x292034 } else { 0x221b2b },
            border: if is_focused { 0x8656a8 } else { 0x3f2e54 },
        },
        Some(_) => CardSurface {
            bg: if is_focused { 0x2e261b } else { 0x262018 },
            border: if is_focused { 0xb08a3b } else { 0x4a3b26 },
        },
        None => CardSurface {
            bg: if is_focused {
                TAB_ACTIVE_COLOR
            } else {
                BAR_COLOR
            },
            border: if is_focused {
                FOCUS_COLOR
            } else {
                BORDER_COLOR
            },
        },
    }
}

fn status_badges_row(sl: &AgentStatusLine) -> Option<Div> {
    if sl.model.is_none() && sl.effort.is_none() && sl.context_pct.is_none() {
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

    Some(row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_cycle_modes_to_distinct_card_surfaces() {
        let default = card_surface(None, false);
        let plan = card_surface(Some("plan"), false);
        let accept = card_surface(Some("accept-edits"), false);
        let auto = card_surface(Some("auto"), false);
        let other = card_surface(Some("custom"), false);

        assert_eq!(default, CardSurface { bg: BAR_COLOR, border: BORDER_COLOR });
        assert_eq!(plan, CardSurface { bg: 0x172130, border: 0x294163 });
        assert_eq!(accept, CardSurface { bg: 0x18251e, border: 0x2c4b39 });
        assert_eq!(auto, CardSurface { bg: 0x221b2b, border: 0x3f2e54 });
        assert_ne!(plan.bg, default.bg);
        assert_ne!(accept.bg, default.bg);
        assert_ne!(auto.bg, default.bg);
        assert_ne!(other.bg, default.bg);
        assert_ne!(plan.bg, accept.bg);
        assert_ne!(accept.bg, auto.bg);
        assert_ne!(plan.bg, auto.bg);

        assert_ne!(plan.bg, card_surface(Some("plan"), true).bg);
        assert_ne!(accept.bg, card_surface(Some("accept-edits"), true).bg);
        assert_ne!(auto.bg, card_surface(Some("auto"), true).bg);
        assert_ne!(other.bg, card_surface(Some("custom"), true).bg);
    }
}
