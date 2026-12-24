//! The plan limits in the status bar: what is left of the session of each agent, and all of them
//! in a card that opens over it.

use gpui_kit::{
    Anchor, App, Context, Div, Hsla, IntoElement, Render, Window,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        popover::Popover,
        progress::Progress,
    },
    div,
    prelude::{ParentElement as _, Styled as _},
    px,
};
use jiff::{Timestamp, tz::TimeZone};
use trm_proto::{AgentUsage, UsageWindow, UsageWindowKind};

use crate::{
    client::Handle,
    icons::agent_logo,
    usage::{self, Level},
};

const CARD_WIDTH: f32 = 320.0;
const LOGO_SIZE: f32 = 14.0;

pub struct UsageMeter {
    handle: Handle,
}

impl UsageMeter {
    pub fn new(handle: Handle) -> Self {
        Self { handle }
    }

    pub fn set_handle(&mut self, handle: Handle, cx: &mut Context<Self>) {
        self.handle = handle;
        cx.notify();
    }
}

impl Render for UsageMeter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let agents = self.handle.read(|m| m.usage.clone());
        // Nothing to say, for instance without any of these agents installed.
        if agents.is_empty() {
            return div();
        }
        let now = Timestamp::now().as_second();
        let sentences: Vec<String> = agents.iter().map(|a| usage::sentence(a, now)).collect();
        let sentences = sentences.join("\n");
        let figures = agents.iter().map(|agent| {
            let color = usage::session_left(agent, now)
                .map_or(cx.theme().muted_foreground, |percent| {
                    level_color(percent, cx)
                });
            div()
                .flex()
                .items_center()
                .gap(px(4.0))
                .children(agent_logo(agent.agent).map(|logo| logo.size(px(LOGO_SIZE))))
                .child(div().text_color(color).child(usage::figure(agent, now)))
        });
        let trigger = Button::new("usage-meter")
            .ghost()
            .xsmall()
            .h(px(20.0))
            .px(px(8.0))
            .accessibility_label(sentences.clone())
            .tooltip(sentences)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .children(figures),
            );
        let handle = self.handle.clone();
        div().child(
            Popover::new("usage-card")
                .anchor(Anchor::BottomRight)
                .trigger(trigger)
                .content(move |_, _, cx| {
                    let now = Timestamp::now().as_second();
                    let zone = TimeZone::system();
                    let agents = handle.read(|m| m.usage.clone());
                    div()
                        .w(px(CARD_WIDTH))
                        .flex()
                        .flex_col()
                        .gap(px(16.0))
                        .text_xs()
                        .children(agents.iter().map(|agent| agent_card(agent, now, &zone, cx)))
                }),
        )
    }
}

fn level_color(percent: u8, cx: &App) -> Hsla {
    let theme = cx.theme();
    match usage::level(percent) {
        Level::Normal => theme.muted_foreground,
        Level::Low => theme.warning,
        Level::Critical => theme.danger,
    }
}

fn agent_card(agent: &AgentUsage, now: i64, zone: &TimeZone, cx: &App) -> Div {
    let theme = cx.theme();
    let name = agent.agent.name();
    let heading = div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .children(agent_logo(agent.agent).map(|logo| logo.size(px(LOGO_SIZE))))
        .child(div().flex_1().text_color(theme.foreground).child(name))
        .child(
            div()
                .text_color(theme.muted_foreground)
                .child(usage::age(agent.read_at, now)),
        );
    let card = div().flex().flex_col().gap(px(8.0)).child(heading);
    if agent.groups.is_empty() {
        return card.child(
            div()
                .text_color(theme.muted_foreground)
                .child(format!("{name} gave no plan limits.")),
        );
    }
    card.children(agent.groups.iter().enumerate().map(|(index, group)| {
        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .children((!group.name.is_empty()).then(|| {
                div()
                    .truncate()
                    .text_color(theme.muted_foreground)
                    .child(group.name.clone())
            }))
            .children(group.windows.iter().map(|window| {
                let id = format!("usage-{name}-{index}-{:?}", window.kind);
                window_row(id, window, now, zone, cx)
            }))
    }))
}

fn window_row(id: String, window: &UsageWindow, now: i64, zone: &TimeZone, cx: &App) -> Div {
    let theme = cx.theme();
    let label = match window.kind {
        UsageWindowKind::Session => "Session",
        UsageWindowKind::Week => "Week",
    };
    let left = usage::left(window, now);
    let resets = match (left, window.resets_at) {
        (None, _) => "refilled".to_owned(),
        (Some(_), Some(at)) => usage::reset_time(at, now, zone).unwrap_or_default(),
        (Some(_), None) => String::new(),
    };
    let color = left.map_or(theme.muted_foreground, |percent| level_color(percent, cx));
    let bar = Progress::new(id)
        .xsmall()
        .value(left.map_or(0.0, f32::from))
        .color(color)
        .accessibility_label(format!("{label} left"));
    let figure = left.map_or_else(|| "—".to_owned(), |percent| format!("{percent}%"));
    div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(div().flex_none().w(px(56.0)).child(label))
        .child(div().flex_1().min_w(px(0.0)).child(bar))
        .child(
            div()
                .flex_none()
                .w(px(36.0))
                .text_right()
                .text_color(color)
                .child(figure),
        )
        .child(
            div()
                .flex_none()
                .w(px(84.0))
                .text_right()
                .text_color(theme.muted_foreground)
                .child(resets),
        )
}
