//! Controls the tool panels share, so that they look and behave the same.

use gpui_kit::{
    AnyElement, App, Div, ElementId, FocusHandle, FontWeight, Hsla, IntoElement as _, SharedString,
    Stateful, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        empty::{Empty, EmptyDescription, EmptyHeader, EmptyTitle},
        spinner::Spinner,
    },
    div,
    prelude::{InteractiveElement as _, ParentElement as _, Styled as _},
    px, rgb,
};

use trm_proto::{AgentKind, AgentStatus};

use crate::{
    FONT_FAMILY,
    client::Status,
    icons::agent_logo,
    theme::{SHELLS_COLOR, SUBAGENTS_COLOR},
};

/// Height of every control in a panel: small text, but a target that is easy to hit.
pub const CONTROL_HEIGHT: f32 = 24.0;

/// A button with a label, and an icon if `icon()` is called on it.
pub fn text_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id)
        .label(label)
        .xsmall()
        .h(px(CONTROL_HEIGHT))
        .px(px(8.0))
}

/// A button with only an icon, named by its tooltip.
pub fn icon_button(
    id: impl Into<ElementId>,
    icon: IconName,
    tooltip: impl Into<SharedString>,
) -> Button {
    Button::new(id)
        .icon(Icon::new(icon))
        .xsmall()
        .size(px(CONTROL_HEIGHT))
        .ghost()
        .tooltip(tooltip)
}

/// A row of a list that does something when chosen. As a button it is reachable with Tab, and
/// clicking it leaves the keyboard where it was, usually in the terminal.
///
/// Its content goes in one child as wide as the row.
pub fn row_button(id: impl Into<ElementId>) -> Button {
    Button::new(id)
        .ghost()
        .xsmall()
        .w_full()
        .flex_shrink(1.0)
        .min_w(px(0.0))
        .h(px(CONTROL_HEIGHT))
        .px(px(6.0))
}

/// The chevron of something that expands.
pub fn disclosure_icon(expanded: bool) -> Icon {
    Icon::new(if expanded {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    })
    .xsmall()
}

/// What a panel shows when it has nothing to list, and how to change that.
pub fn empty_state(title: impl Into<SharedString>, description: impl Into<SharedString>) -> Empty {
    Empty::new().header(
        EmptyHeader::new()
            .title(EmptyTitle::new().text_sm().child(title.into()))
            .description(EmptyDescription::new().text_xs().child(description.into())),
    )
}

/// The root of a panel: takes the focus when clicked and keeps the keys of its controls.
pub fn panel_root(id: &'static str, focus: &FocusHandle, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    let own_focus = focus.clone();
    div()
        .id(id)
        .track_focus(focus)
        .on_key_down(move |_, window, cx| keep_control_keys(&own_focus, window, cx))
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(theme.background)
        .text_color(theme.foreground)
}

/// A line that says why there is nothing to see, or how to change that.
pub fn notice(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .flex_none()
        .p(px(12.0))
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

/// The name of a group of rows.
pub fn section_heading(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .flex_none()
        .pt(px(12.0))
        .pb(px(4.0))
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

/// Commands and their output.
pub fn code_block(text: impl Into<SharedString>, cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .p(px(8.0))
        .rounded(theme.radius)
        .bg(theme.background)
        .font_family(FONT_FAMILY)
        .text_xs()
        .text_color(theme.foreground)
        .child(text.into())
}

/// The bar over the content of a file, with the button that closes it.
pub fn viewer_header(title: impl Into<SharedString>, close: Button, cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .flex_none()
        .pl(px(12.0))
        .pr(px(4.0))
        .py(px(4.0))
        .flex()
        .items_center()
        .gap(px(8.0))
        .bg(theme.secondary)
        .text_xs()
        .text_color(theme.muted_foreground)
        .child(div().flex_1().min_w(px(0.0)).truncate().child(title.into()))
        .child(close)
}

/// The question before something that cannot be undone. The caller adds its buttons.
///
/// It stays in the panel because the kit's `AlertDialog` takes Enter as "yes" even while its
/// Cancel button has the focus.
pub fn confirm_card(
    title: impl Into<SharedString>,
    consequences: impl Into<SharedString>,
    cx: &App,
) -> Div {
    let theme = cx.theme();
    div()
        .flex_none()
        .m(px(8.0))
        .p(px(12.0))
        .rounded(theme.radius)
        .bg(theme.secondary)
        .border_1()
        .border_color(theme.input)
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(div().text_sm().child(title.into()))
        .child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(consequences.into()),
        )
}

/// The buttons at the end of a form or question.
pub fn button_row() -> Div {
    div().flex().flex_wrap().justify_end().gap(px(8.0))
}

/// How a daemon connection is shown: icon, color and word, never the color alone.
pub fn connection_status(status: Option<&Status>, cx: &App) -> (AnyElement, Hsla, &'static str) {
    let theme = cx.theme();
    let icon = |name: IconName| Icon::new(name).xsmall().into_any_element();
    match status {
        Some(Status::Connected) => (icon(IconName::CircleCheck), theme.success, "Connected"),
        Some(Status::Connecting) => (
            Spinner::new().xsmall().into_any_element(),
            theme.warning,
            "Connecting…",
        ),
        Some(Status::Failed(_)) => (icon(IconName::CircleX), theme.danger, "Failed"),
        None => (
            icon(IconName::Minus),
            theme.muted_foreground,
            "Disconnected",
        ),
    }
}

/// What an agent is doing, by shape and color.
pub fn agent_status_icon(status: AgentStatus, cx: &App) -> Icon {
    let icon = match status {
        AgentStatus::WaitingApproval => IconName::CircleAlert,
        AgentStatus::RateLimited => IconName::TriangleAlert,
        AgentStatus::Working => IconName::CircleDot,
        AgentStatus::WaitingSubagents => IconName::Hourglass,
        AgentStatus::WaitingShells => IconName::SquareTerminal,
        AgentStatus::Done => IconName::CircleCheck,
        AgentStatus::Idle => IconName::Circle,
    };
    Icon::new(icon)
        .xsmall()
        .text_color(agent_status_color(status, cx))
}

/// Which agent it is, by its logo, and what it is doing, by color. The color says it alone, so
/// the control that holds the logo also has to say it in words.
pub fn agent_state_logo(agent: AgentKind, status: AgentStatus, cx: &App) -> Icon {
    agent_logo(agent)
        .size(px(14.0))
        .text_color(agent_status_color(status, cx))
}

fn agent_status_color(status: AgentStatus, cx: &App) -> Hsla {
    let theme = cx.theme();
    match status {
        AgentStatus::WaitingApproval => theme.warning,
        AgentStatus::RateLimited => theme.danger,
        AgentStatus::Working => theme.primary,
        AgentStatus::WaitingSubagents => rgb(SUBAGENTS_COLOR).into(),
        AgentStatus::WaitingShells => rgb(SHELLS_COLOR).into(),
        AgentStatus::Done => theme.success,
        AgentStatus::Idle => theme.muted_foreground,
    }
}

/// Stops the keys meant for a control of a panel, which would otherwise bubble up to the
/// terminal. With only the panel's background focused they go on: it takes no keys itself.
pub fn keep_control_keys(panel: &FocusHandle, window: &mut Window, cx: &mut App) {
    // Stopping a key meant for a text field would also stop its text from being inserted.
    if !panel.is_focused(window) && !window.has_focused_input(cx) {
        cx.stop_propagation();
    }
}

/// What the tests of the panels share.
#[cfg(test)]
pub mod test_support {
    use gpui_kit::{
        AppContext as _, Context, ElementId, Entity, Render, TestAppContext, VisualTestContext,
        Window, component::Root, px, size, test::TestWindowExt as _,
    };

    use crate::{client::TestDaemon, workbench::layout_math::MIN_DOCK_EXTENT};

    /// Shows a panel in the narrowest dock, with the requests it makes on opening discarded.
    pub fn open_narrow<'a, P: Render>(
        daemon: &TestDaemon,
        cx: &'a mut TestAppContext,
        panel: impl FnOnce(&mut Window, &mut Context<P>) -> P + 'static,
    ) -> (Entity<P>, &'a mut VisualTestContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(cx);
        });
        let mut shown = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let panel = cx.new(|cx| panel(window, cx));
            shown = Some(panel.clone());
            Root::new(panel, window, cx)
        });
        cx.simulate_resize(size(px(MIN_DOCK_EXTENT), px(900.0)));
        cx.run_until_parked();
        while daemon.next_request().is_some() {}
        let Some(panel) = shown else {
            panic!("the window was not built");
        };
        (panel, cx)
    }

    pub fn click(cx: &mut VisualTestContext, id: impl Into<ElementId>) {
        cx.update(|window, cx| {
            window.render_frame(cx);
            window.click(id, cx);
        });
        cx.run_until_parked();
    }

    pub fn is_shown(cx: &mut VisualTestContext, id: impl Into<ElementId>) -> bool {
        cx.update(|window, cx| {
            window.render_frame(cx);
            window.try_find(id).is_some()
        })
    }

    /// Fails if a control is cut by the edge of the dock or too small to hit.
    pub fn assert_fit(cx: &mut VisualTestContext, ids: impl IntoIterator<Item = ElementId>) {
        cx.update(|window, cx| {
            window.render_frame(cx);
            for id in ids {
                let bounds = window.find(id.clone()).bounds();
                assert!(
                    bounds.right() <= px(MIN_DOCK_EXTENT),
                    "{id} is cut: {bounds:?}"
                );
                assert!(
                    bounds.size.height >= px(24.0),
                    "{id} is too small: {bounds:?}"
                );
            }
        });
    }
}
