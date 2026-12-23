//! Dockable Daemons panel: configure WSL and SSH `trm-daemon` connections.

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Div, Entity, EventEmitter, FocusHandle, Focusable,
    IntoElement, KeyDownEvent, Render, SharedString, Subscription, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, FocusTrapElement as _, Icon, Sizable as _,
        alert::Alert,
        button::{Button, ButtonGroup, ButtonVariants as _},
        checkbox::Checkbox,
        dock::{BasePanel, Panel, PanelEvent},
        empty::{Empty, EmptyContent},
        form::{field, v_form},
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement as _,
        tooltip::Tooltip,
    },
    div,
    prelude::{
        FluentBuilder as _, InteractiveElement as _, ParentElement as _,
        StatefulInteractiveElement as _, Styled as _,
    },
    px, rems,
};

use super::{
    catalogue::DAEMONS_PANEL_NAME,
    controls::{
        button_row, connection_status, empty_state, icon_button, keep_control_keys, text_button,
    },
    tool_panel::ToolPanel,
};
use crate::{
    client::{Handle, Status},
    daemons::{DaemonEntry, DaemonId, DaemonManager, DaemonTransport, slug_for_name},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransportKind {
    Wsl,
    Ssh,
}

impl TransportKind {
    const ALL: [Self; 2] = [Self::Wsl, Self::Ssh];

    fn label(self) -> &'static str {
        match self {
            Self::Wsl => "WSL",
            Self::Ssh => "SSH",
        }
    }

    fn target_label(self) -> &'static str {
        match self {
            Self::Wsl => "WSL distro (optional)",
            Self::Ssh => "SSH host / alias",
        }
    }

    fn target_placeholder(self) -> &'static str {
        match self {
            Self::Wsl => "default distro",
            Self::Ssh => "user@host or ssh alias",
        }
    }
}

struct DaemonForm {
    editing_id: Option<DaemonId>,
    kind: TransportKind,
    name: Entity<InputState>,
    target: Entity<InputState>,
    remote_wsl: Entity<InputState>,
    daemon_path: Entity<InputState>,
    socket: Entity<InputState>,
    via_wsl: bool,
    auto_connect: bool,
    error: Option<SharedString>,
    /// Holds Tab inside the form, so that it cannot wander into the terminal.
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl DaemonForm {
    /// The form for `entry`, or for a new SSH daemon.
    fn new(
        entry: Option<&DaemonEntry>,
        window: &mut Window,
        cx: &mut Context<DaemonsPanel>,
    ) -> Self {
        let (kind, target, remote_wsl, via_wsl) = match entry.map(|e| &e.transport) {
            Some(DaemonTransport::Wsl { distro, .. }) => {
                (TransportKind::Wsl, distro.clone(), None, false)
            }
            Some(DaemonTransport::Ssh {
                host,
                wsl_distro,
                via_wsl,
                ..
            }) => (
                TransportKind::Ssh,
                Some(host.clone()),
                wsl_distro.clone(),
                *via_wsl,
            ),
            None => (TransportKind::Ssh, None, None, false),
        };
        let name = entry.map(|e| e.name.clone());
        let daemon_path = entry.map_or("trm-daemon", |e| e.transport.daemon_path());
        let socket = entry.and_then(|e| e.transport.socket());

        let mut subscriptions = Vec::new();
        let mut input = |placeholder: &'static str, value: &str| {
            let value = value.to_owned();
            let state = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            });
            subscriptions.push(cx.subscribe_in(
                &state,
                window,
                |panel, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => panel.save_form(window, cx),
                    InputEvent::Change => panel.edit_form(cx, |_| {}),
                    InputEvent::Focus | InputEvent::Blur => {}
                },
            ));
            state
        };
        Self {
            editing_id: entry.map(|e| e.id.clone()),
            kind,
            name: input("e.g. Desarrollo", name.as_deref().unwrap_or_default()),
            target: input(
                kind.target_placeholder(),
                target.as_deref().unwrap_or_default(),
            ),
            remote_wsl: input(
                "none (Linux SSH)",
                remote_wsl.as_deref().unwrap_or_default(),
            ),
            daemon_path: input("trm-daemon", daemon_path),
            socket: input("default socket", socket.unwrap_or_default()),
            via_wsl,
            auto_connect: entry.is_none_or(|e| e.auto_connect),
            error: None,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    fn build_entry(&self, existing: &[DaemonEntry], cx: &App) -> DaemonEntry {
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let optional = |input| Some(text(input)).filter(|value| !value.is_empty());
        let name = text(&self.name);
        let id = self
            .editing_id
            .clone()
            .unwrap_or_else(|| slug_for_name(&name, existing));
        let daemon_path = text(&self.daemon_path);
        let socket = optional(&self.socket);
        let transport = match self.kind {
            TransportKind::Wsl => DaemonTransport::Wsl {
                distro: optional(&self.target),
                daemon_path,
                socket,
            },
            TransportKind::Ssh => DaemonTransport::Ssh {
                host: text(&self.target),
                wsl_distro: optional(&self.remote_wsl),
                via_wsl: self.via_wsl,
                daemon_path,
                socket,
            },
        };
        DaemonEntry {
            id,
            name,
            transport,
            auto_connect: self.auto_connect,
        }
    }
}

pub struct DaemonsPanel {
    daemons: DaemonManager,
    focus: FocusHandle,
    form: Option<DaemonForm>,
    error: Option<SharedString>,
}

impl DaemonsPanel {
    pub fn new(daemons: DaemonManager, cx: &mut Context<Self>) -> Self {
        Self {
            daemons,
            focus: cx.focus_handle(),
            form: None,
            error: None,
        }
    }

    /// Shows the form for `entry`, or an empty one, with the keyboard on its first field.
    fn open_form(
        &mut self,
        entry: Option<&DaemonEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = DaemonForm::new(entry, window, cx);
        form.name.update(cx, |name, cx| name.focus(window, cx));
        self.form = Some(form);
        cx.notify();
    }

    fn close_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.form = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Applies `edit` to the open form, whose last error no longer holds.
    fn edit_form(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut DaemonForm)) {
        if let Some(form) = &mut self.form {
            edit(form);
            form.error = None;
            cx.notify();
        }
    }

    fn save_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.form else {
            return;
        };
        let entry = form.build_entry(&self.daemons.entries(), cx);
        let result = if form.editing_id.is_some() {
            self.daemons.update_entry(entry)
        } else {
            self.daemons.add_entry(entry)
        };
        match result {
            Ok(()) => {
                self.error = None;
                self.close_form(window, cx);
            }
            Err(err) => {
                form.error = Some(err.to_string().into());
                cx.notify();
            }
        }
    }

    /// Keys that no control took. What this lets through is typed into the terminal.
    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let on_background = self.focus.is_focused(window)
            || self
                .form
                .as_ref()
                .is_some_and(|form| form.focus.is_focused(window));
        if self.form.is_some() {
            match event.keystroke.key.as_str() {
                "escape" => {
                    self.close_form(window, cx);
                    cx.stop_propagation();
                    return;
                }
                "enter" if on_background => {
                    self.save_form(window, cx);
                    cx.stop_propagation();
                    return;
                }
                _ if on_background => {
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }
        keep_control_keys(&self.focus, window, cx);
    }

    fn render_form(&self, form: &DaemonForm, cx: &mut Context<Self>) -> AnyElement {
        let (title, save) = if form.editing_id.is_some() {
            ("Edit daemon", "Save changes")
        } else {
            ("Add daemon", "Add daemon")
        };
        let kinds = TransportKind::ALL.map(|kind| {
            let button = Button::new(kind.label())
                .label(kind.label())
                .on_click(cx.listener(move |panel, _, window, cx| {
                    panel.edit_form(cx, |form| form.kind = kind);
                    if let Some(form) = &panel.form {
                        form.target.update(cx, |target, cx| {
                            target.set_placeholder(kind.target_placeholder(), window, cx);
                        });
                    }
                }));
            if form.kind == kind {
                button.primary()
            } else {
                button
            }
        });
        let text_field = |label: &'static str, input: &Entity<InputState>| {
            field()
                .label(label)
                .child(Input::new(input).small().aria_label(label))
        };

        div()
            .p(px(12.0))
            .rounded(cx.theme().radius)
            .bg(cx.theme().secondary)
            .border_1()
            .border_color(cx.theme().border)
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(div().text_sm().child(title))
            .child(
                v_form()
                    .label_text_size(rems(0.75))
                    .child(text_field("Name", &form.name))
                    .child(
                        field()
                            .label("Transport")
                            .child(ButtonGroup::new("daemon-transport").small().children(kinds)),
                    )
                    .child(text_field(form.kind.target_label(), &form.target))
                    .when(form.kind == TransportKind::Ssh, |this| {
                        this.child(
                            text_field("Remote WSL distro", &form.remote_wsl)
                                .description("Only when the SSH host is Windows."),
                        )
                        .child(
                            field().label_indent(false).child(
                                Checkbox::new("daemon-via-wsl")
                                    .label("Use WSL ssh (reuse WSL ~/.ssh/config)")
                                    .small()
                                    .text_xs()
                                    .checked(form.via_wsl)
                                    .on_change(cx.listener(|panel, checked: &bool, _, cx| {
                                        panel.edit_form(cx, |form| form.via_wsl = *checked);
                                    })),
                            ),
                        )
                    })
                    .child(text_field("Daemon binary", &form.daemon_path))
                    .child(text_field("Socket (optional)", &form.socket))
                    .child(
                        field().label_indent(false).child(
                            Checkbox::new("daemon-auto-connect")
                                .label("Connect automatically on startup")
                                .small()
                                .text_xs()
                                .checked(form.auto_connect)
                                .on_change(cx.listener(|panel, checked: &bool, _, cx| {
                                    panel.edit_form(cx, |form| form.auto_connect = *checked);
                                })),
                        ),
                    ),
            )
            .children(
                form.error
                    .clone()
                    .map(|error| Alert::error("daemon-form-error", error).small().text_xs()),
            )
            .child(
                button_row()
                    .child(
                        Button::new("daemon-cancel")
                            .label("Cancel")
                            .small()
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.close_form(window, cx);
                            })),
                    )
                    .child(
                        Button::new("daemon-save")
                            .label(save)
                            .small()
                            .primary()
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.save_form(window, cx);
                            })),
                    ),
            )
            .focus_trap("daemon-form", &form.focus)
            .into_any_element()
    }

    /// Connection buttons with their label, then the entry's own ones as icons.
    fn render_actions(
        &self,
        entry: &DaemonEntry,
        status: Option<&Status>,
        can_remove: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let labelled = |id: &'static str, icon, label: &'static str| {
            text_button(id, label).icon(Icon::new(icon))
        };
        let id = entry.id.clone();
        let mut connection = div().flex().flex_wrap().gap(px(4.0));
        if let Some(status) = status {
            let reconnect_id = id.clone();
            let reconnect = labelled("reconnect", IconName::RefreshCw, "Reconnect").on_click(
                cx.listener(move |panel, _, _, cx| {
                    panel.daemons.reconnect(&reconnect_id);
                    cx.notify();
                }),
            );
            // The way out of a failure stands out; otherwise nothing needs doing.
            let failed = matches!(status, Status::Failed(_));
            connection = connection
                .child(if failed { reconnect } else { reconnect.ghost() })
                .child(
                    labelled("disconnect", IconName::Unplug, "Disconnect")
                        .ghost()
                        .on_click(cx.listener(move |panel, _, _, cx| {
                            panel.daemons.disconnect(&id);
                            cx.notify();
                        })),
                );
        } else {
            connection = connection.child(labelled("connect", IconName::Plug, "Connect").on_click(
                cx.listener(move |panel, _, _, cx| {
                    panel.daemons.connect(&id);
                    cx.notify();
                }),
            ));
        }

        let edited = entry.clone();
        let removed = entry.id.clone();
        div()
            .flex()
            .flex_wrap()
            .justify_between()
            .gap(px(4.0))
            .child(connection)
            .child(
                div()
                    .flex()
                    .gap(px(4.0))
                    .child(
                        icon_button("edit", IconName::Pencil, "Edit daemon").on_click(cx.listener(
                            move |panel, _, window, cx| {
                                panel.open_form(Some(&edited), window, cx);
                            },
                        )),
                    )
                    .when(can_remove, |this| {
                        this.child(
                            icon_button("remove", IconName::Trash, "Remove daemon").on_click(
                                cx.listener(move |panel, _, _, cx| {
                                    panel.error = panel
                                        .daemons
                                        .remove_entry(&removed)
                                        .err()
                                        .map(|err| err.to_string().into());
                                    cx.notify();
                                }),
                            ),
                        )
                    }),
            )
    }

    fn render_entry(
        &self,
        entry: &DaemonEntry,
        can_remove: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let status = self.daemons.status_for(&entry.id);
        let (icon, color, status_text) = connection_status(status.as_ref(), cx);
        let theme = cx.theme();
        let place: SharedString = match &entry.transport {
            DaemonTransport::Wsl { distro, .. } => match distro {
                Some(d) if !d.is_empty() => format!("WSL · {d}"),
                _ => "WSL · default".to_owned(),
            },
            DaemonTransport::Ssh {
                host, wsl_distro, ..
            } => match wsl_distro.as_deref().filter(|d| !d.is_empty()) {
                Some(distro) => format!("SSH · {host} ({distro})"),
                None => format!("SSH · {host}"),
            },
        }
        .into();
        // Names and hosts are cut to the width of the dock; the tooltip has them whole.
        let whole = SharedString::from(format!("{}\n{place}", entry.name));

        div()
            .id(SharedString::from(entry.id.to_string()))
            .p(px(8.0))
            .rounded(theme.radius)
            .bg(theme.secondary)
            .border_1()
            .border_color(theme.border)
            .text_xs()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .id("summary")
                    .tooltip(move |window, cx| Tooltip::new(whole.clone()).build(window, cx))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(div().flex_none().text_color(color).child(icon))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_sm()
                                    .text_color(theme.foreground)
                                    .child(entry.name.clone()),
                            )
                            .child(div().flex_none().text_color(color).child(status_text)),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_color(theme.muted_foreground)
                            .child(place),
                    ),
            )
            .when_some(status.as_ref(), |this, status| match status {
                Status::Failed(message) => {
                    this.child(div().text_color(theme.danger).child(message.clone()))
                }
                Status::Connected | Status::Connecting => this,
            })
            .child(self.render_actions(entry, status.as_ref(), can_remove, cx))
    }

    fn render_empty(cx: &mut Context<Self>) -> Empty {
        empty_state(
            "No daemons",
            "Add the WSL distro or SSH host where trm-daemon runs.",
        )
        .content(
            EmptyContent::new().child(
                Button::new("daemons-empty-add")
                    .label("Add daemon")
                    .small()
                    .primary()
                    .on_click(cx.listener(|panel, _, window, cx| {
                        panel.open_form(None, window, cx);
                    })),
            ),
        )
    }
}

impl ToolPanel for DaemonsPanel {
    /// Lists every daemon through `DaemonManager`, so there is no single one to follow.
    fn set_handle(&mut self, _: Handle) {}
}

impl BasePanel for DaemonsPanel {
    fn panel_name(&self) -> &'static str {
        DAEMONS_PANEL_NAME
    }

    fn closable(&self, _: &App) -> bool {
        true
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for DaemonsPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Daemons"
    }

    fn toolbar_buttons(
        &mut self,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Vec<Button>> {
        let add = Button::new("daemons-add")
            .icon(Icon::new(IconName::Plus))
            .xsmall()
            .ghost()
            .tooltip("Add daemon")
            .on_click(cx.listener(|panel, _, window, cx| panel.open_form(None, window, cx)));
        Some(vec![add])
    }
}

impl EventEmitter<PanelEvent> for DaemonsPanel {}

impl Focusable for DaemonsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for DaemonsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entries = self.daemons.entries();
        let can_remove = entries.len() > 1;
        let warning = self
            .daemons
            .warning()
            .map(|message| Alert::warning("daemons-warning", message).small().text_xs());
        let error = self.error.clone().map(|message| {
            Alert::error("daemons-error", message)
                .small()
                .text_xs()
                .on_close(cx.listener(|panel, _, _, cx| {
                    panel.error = None;
                    cx.notify();
                }))
        });
        let form = self.form.as_ref().map(|form| self.render_form(form, cx));
        let empty = (entries.is_empty() && form.is_none()).then(|| Self::render_empty(cx));
        let cards: Vec<_> = entries
            .iter()
            .map(|entry| self.render_entry(entry, can_remove, cx))
            .collect();

        div()
            .id("daemons-panel")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                div()
                    .size_full()
                    .p(px(8.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .children(warning)
                    .children(error)
                    .children(form)
                    .children(empty)
                    .children(cards)
                    .overflow_y_scrollbar(),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{TestAppContext, component::Root, size, test::TestWindowExt as _};

    use super::*;
    use crate::workbench::layout_math::{DEFAULT_RIGHT_DOCK_WIDTH, MIN_DOCK_EXTENT};

    #[gpui_kit::test]
    fn every_control_fits_in_the_narrowest_dock(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(cx);
        });
        let daemons = DaemonManager::single_for_test(Handle::disconnected_for_test());
        let (_, cx) = cx.add_window_view(|window, cx| {
            let panel = cx.new(|cx| DaemonsPanel::new(daemons, cx));
            Root::new(panel, window, cx)
        });
        for width in [MIN_DOCK_EXTENT, DEFAULT_RIGHT_DOCK_WIDTH] {
            cx.simulate_resize(size(px(width), px(1200.0)));
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.render_frame(cx);
                window.click("edit", cx);
                window.render_frame(cx);
                for id in [
                    "reconnect",
                    "disconnect",
                    "edit",
                    "daemon-cancel",
                    "daemon-save",
                ] {
                    let bounds = window.find(id).bounds();
                    assert!(
                        bounds.right() <= px(width),
                        "{id} is cut at {width} px: {bounds:?}"
                    );
                    assert!(
                        bounds.size.height >= px(24.0),
                        "{id} is too small: {bounds:?}"
                    );
                }
                window.click("daemon-cancel", cx);
            });
        }
    }
}
