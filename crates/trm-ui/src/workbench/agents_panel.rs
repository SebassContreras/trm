//! Dockable Agents panel: compact cards for the agents (`claude`, `agy`, `opencode`)
//! running in the active tab, showing their live status and status-line telemetry.

use gpui_kit::{
    App, Context, Div, EventEmitter, FocusHandle, Focusable, IntoElement, Render, Stateful, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Icon,
        dock::{BasePanel, Panel, PanelEvent},
        scroll::ScrollableElement as _,
        tag::Tag,
    },
    div,
    prelude::{
        InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _, Styled as _,
    },
    px, rgb,
};
use trm_proto::AgentStatusLine;

use super::{
    cards::{AgentCard, cards_for_tab, status_label},
    catalogue::AGENTS_PANEL_NAME,
    controls::{agent_status_icon, icon_button, notice, panel_root, row_button},
    git_strip::{pill, render_git_strip_wrapped},
    tool_panel::ToolPanel,
};
use crate::{
    client::Handle,
    theme::{
        self, BAR_COLOR, BORDER_COLOR, FOCUS_COLOR, SIDEBAR_COLOR, TAB_ACTIVE_COLOR, TEXT_COLOR,
    },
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
}

impl ToolPanel for AgentsPanel {
    fn set_handle(&mut self, handle: Handle) {
        self.handle = handle;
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

impl AgentsPanel {
    fn render_card(
        &self,
        card: &AgentCard,
        is_focused: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let session = card.session;
        let status = status_label(card.status);
        let cycle_mode = card
            .status_line
            .as_ref()
            .and_then(|sl| sl.cycle_mode.as_deref());
        let surface = card_surface(cycle_mode, is_focused);
        let theme = cx.theme();

        // The whole card shows its pane; the row inside it does the same from the keyboard.
        let header = div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(
                row_button(("agent-show", session.0))
                    .accessibility_label(format!("{}, {status}", card.agent.name()))
                    .tooltip(format!("Show the pane of {}", card.agent.name()))
                    .child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(agent_status_icon(card.status, cx))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_color(theme.foreground)
                                    .child(status),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.handle.focus(session);
                        if window.is_window_active() {
                            this.handle.acknowledge_agent(session);
                        }
                        cx.stop_propagation();
                        cx.notify();
                    })),
            )
            .child(
                icon_button(
                    ("agent-close", session.0),
                    IconName::Close,
                    "End this agent",
                )
                .icon(Icon::new(IconName::Close).text_color(theme.danger))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.handle.kill_session(session);
                    cx.stop_propagation();
                    cx.notify();
                })),
            );
        let indented = || div().pl(px(24.0)).min_w(px(0.0));

        div()
            .id(("agent-card", session.0))
            .flex_none()
            .min_w(px(0.0))
            .mx(px(8.0))
            .p(px(4.0))
            .rounded(theme.radius)
            .border_1()
            .border_color(rgb(surface.border))
            .bg(rgb(surface.bg))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| {
                this.handle.focus(session);
                if window.is_window_active() {
                    this.handle.acknowledge_agent(session);
                }
                cx.notify();
            }))
            .child(header)
            .children(
                card.status_line
                    .as_ref()
                    .and_then(status_badges_row)
                    .map(|row| indented().child(row)),
            )
            .children(
                card.git
                    .as_ref()
                    .map(|info| indented().pb(px(4.0)).child(render_git_strip_wrapped(info))),
            )
    }
}

impl Render for AgentsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (cards, focused) = self.handle.read(|m| (cards_for_tab(m), m.focused));
        let panel = panel_root("agents-panel", &self.focus, cx);
        if cards.is_empty() {
            return panel.child(notice("No agents running in the active tab.", cx));
        }
        let cards: Vec<Stateful<Div>> = cards
            .iter()
            .map(|card| self.render_card(card, focused == Some(card.session), cx))
            .collect();
        panel.child(
            div().flex_1().min_h(px(0.0)).child(
                div()
                    .size_full()
                    .py(px(8.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .children(cards)
                    .overflow_y_scrollbar(),
            ),
        )
    }
}

fn effort_color(effort: &str) -> u32 {
    match effort {
        "low" => theme::EFFORT_LOW,
        "medium" => theme::EFFORT_MEDIUM,
        "high" => theme::EFFORT_HIGH,
        "xhigh" => theme::EFFORT_XHIGH,
        "max" => theme::EFFORT_MAX,
        _ => TEXT_COLOR,
    }
}

fn status_badge(color: u32) -> Tag {
    pill(SIDEBAR_COLOR, color, BORDER_COLOR).gap(px(4.0))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CardSurface {
    bg: u32,
    border: u32,
}

/// Returns the card background and border colors for an agent's active `cycle_mode`.
/// Colors are shared across agents, staying low-saturation and dark-zinc based
/// so they harmonize with `trm` and keep WCAG AA contrast (>= 4.5:1) against `TEXT_PRIMARY`,
/// `TEXT_COLOR`, and `TEXT_MUTED`.
fn card_surface(cycle_mode: Option<&str>, is_focused: bool) -> CardSurface {
    let tint = match cycle_mode {
        Some("plan") => theme::MODE_PLAN,
        Some("accept-edits") => theme::MODE_ACCEPT_EDITS,
        Some("auto") => theme::MODE_AUTO,
        Some("manual") | None => theme::ModeTint {
            bg: BAR_COLOR,
            bg_focused: TAB_ACTIVE_COLOR,
            border: BORDER_COLOR,
            border_focused: FOCUS_COLOR,
        },
        Some(_) => theme::MODE_OTHER,
    };
    if is_focused {
        CardSurface {
            bg: tint.bg_focused,
            border: tint.border_focused,
        }
    } else {
        CardSurface {
            bg: tint.bg,
            border: tint.border,
        }
    }
}

fn status_badges_row(sl: &AgentStatusLine) -> Option<Div> {
    if sl.model.is_none() && sl.effort.is_none() {
        return None;
    }

    let mut row = div()
        .min_w(px(0.0))
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(5.0));

    if let Some(model) = &sl.model {
        row = row.child(status_badge(theme::MODEL_COLOR).child(model.clone()));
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
        assert_eq!(card_surface(Some("manual"), false), default);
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
