//! Dockable Daemons panel: configure WSL and SSH `trm-daemon` connections.

use gpui_kit::{
    App, Context, Div, EventEmitter, FocusHandle, Focusable, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, Render, Window,
    component::{
        IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        dock::{BasePanel, Panel, PanelEvent},
    },
    div,
    prelude::{
        FluentBuilder as _, InteractiveElement as _, ParentElement as _,
        StatefulInteractiveElement as _, Styled as _,
    },
    px, rgb,
};

use super::{catalogue::DAEMONS_PANEL_NAME, small_button, tool_panel::ToolPanel};
use crate::{
    BAR_COLOR, BORDER_COLOR, DANGER_COLOR, DIVIDER_COLOR, FOCUS_COLOR, SIDEBAR_COLOR, TEXT_COLOR,
    TEXT_MUTED, TEXT_PRIMARY,
    client::{Handle, Status},
    daemons::{DaemonEntry, DaemonId, DaemonManager, DaemonTransport, slug_for_name},
};

const COLOR_CONNECTED: u32 = 0x22c55e;
const COLOR_CONNECTING: u32 = 0xeab308;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransportKind {
    Wsl,
    Ssh,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FormField {
    Name,
    Target,
    RemoteWsl,
    DaemonPath,
    Socket,
}

#[derive(Debug, Clone)]
struct DaemonForm {
    editing_id: Option<DaemonId>,
    name: String,
    kind: TransportKind,
    target: String,
    remote_wsl: String,
    via_wsl: bool,
    daemon_path: String,
    socket: String,
    auto_connect: bool,
    focused: FormField,
    error: Option<String>,
}

impl DaemonForm {
    fn new_ssh() -> Self {
        Self {
            editing_id: None,
            name: String::new(),
            kind: TransportKind::Ssh,
            target: String::new(),
            remote_wsl: String::new(),
            via_wsl: false,
            daemon_path: "trm-daemon".to_owned(),
            socket: String::new(),
            auto_connect: true,
            focused: FormField::Name,
            error: None,
        }
    }

    fn from_entry(entry: &DaemonEntry) -> Self {
        let (kind, target, remote_wsl, via_wsl, daemon_path, socket) = match &entry.transport {
            DaemonTransport::Wsl {
                distro,
                daemon_path,
                socket,
            } => (
                TransportKind::Wsl,
                distro.clone().unwrap_or_default(),
                String::new(),
                false,
                daemon_path.clone(),
                socket.clone().unwrap_or_default(),
            ),
            DaemonTransport::Ssh {
                host,
                wsl_distro,
                via_wsl,
                daemon_path,
                socket,
            } => (
                TransportKind::Ssh,
                host.clone(),
                wsl_distro.clone().unwrap_or_default(),
                *via_wsl,
                daemon_path.clone(),
                socket.clone().unwrap_or_default(),
            ),
        };
        Self {
            editing_id: Some(entry.id.clone()),
            name: entry.name.clone(),
            kind,
            target,
            remote_wsl,
            via_wsl,
            daemon_path,
            socket,
            auto_connect: entry.auto_connect,
            focused: FormField::Name,
            error: None,
        }
    }

    fn field_mut(&mut self, field: FormField) -> &mut String {
        match field {
            FormField::Name => &mut self.name,
            FormField::Target => &mut self.target,
            FormField::RemoteWsl => &mut self.remote_wsl,
            FormField::DaemonPath => &mut self.daemon_path,
            FormField::Socket => &mut self.socket,
        }
    }

    fn next_field(field: FormField) -> FormField {
        match field {
            FormField::Name => FormField::Target,
            FormField::Target => FormField::RemoteWsl,
            FormField::RemoteWsl => FormField::DaemonPath,
            FormField::DaemonPath => FormField::Socket,
            FormField::Socket => FormField::Name,
        }
    }

    fn build_entry(&self, existing: &[DaemonEntry]) -> DaemonEntry {
        let name = self.name.trim().to_owned();
        let id = self
            .editing_id
            .clone()
            .unwrap_or_else(|| slug_for_name(&name, existing));
        let daemon_path = self.daemon_path.trim().to_owned();
        let socket = {
            let trimmed = self.socket.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        };
        let target_trimmed = self.target.trim();
        let remote_wsl_trimmed = self.remote_wsl.trim();
        let transport = match self.kind {
            TransportKind::Wsl => DaemonTransport::Wsl {
                distro: if target_trimmed.is_empty() {
                    None
                } else {
                    Some(target_trimmed.to_owned())
                },
                daemon_path,
                socket,
            },
            TransportKind::Ssh => DaemonTransport::Ssh {
                host: target_trimmed.to_owned(),
                wsl_distro: if remote_wsl_trimmed.is_empty() {
                    None
                } else {
                    Some(remote_wsl_trimmed.to_owned())
                },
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
    error: Option<String>,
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

    fn save_form(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.form.clone() else {
            return;
        };
        let existing = self.daemons.entries();
        let entry = form.build_entry(&existing);
        let result = if form.editing_id.is_some() {
            self.daemons.update_entry(entry)
        } else {
            self.daemons.add_entry(entry)
        };
        match result {
            Ok(()) => {
                self.form = None;
                self.error = None;
            }
            Err(err) => {
                if let Some(active) = &mut self.form {
                    active.error = Some(err.to_string());
                }
            }
        }
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.form else {
            return;
        };
        let keystroke = &event.keystroke;
        match keystroke.key.as_str() {
            "escape" => {
                self.form = None;
                cx.stop_propagation();
                cx.notify();
            }
            "tab" => {
                form.focused = DaemonForm::next_field(form.focused);
                cx.stop_propagation();
                cx.notify();
            }
            "enter" => {
                cx.stop_propagation();
                self.save_form(cx);
            }
            "backspace" => {
                form.field_mut(form.focused).pop();
                cx.stop_propagation();
                cx.notify();
            }
            _ => {
                if !(keystroke.modifiers.control || keystroke.modifiers.alt)
                    && let Some(ch) = keystroke.key_char.as_deref()
                {
                    form.field_mut(form.focused)
                        .extend(ch.chars().filter(|c| !c.is_control()));
                    cx.stop_propagation();
                    cx.notify();
                }
            }
        }
    }

    fn render_form(&self, form: &DaemonForm, cx: &mut Context<Self>) -> Div {
        let title = if form.editing_id.is_some() {
            "Edit daemon"
        } else {
            "Add daemon"
        };
        let target_label = match form.kind {
            TransportKind::Wsl => "WSL distro (optional)",
            TransportKind::Ssh => "SSH host / alias",
        };
        let target_placeholder = match form.kind {
            TransportKind::Wsl => "default distro",
            TransportKind::Ssh => "user@host or ssh alias",
        };

        let mut box_div = div()
            .m(px(8.0))
            .p(px(10.0))
            .rounded(px(4.0))
            .bg(rgb(BAR_COLOR))
            .border_1()
            .border_color(rgb(BORDER_COLOR))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(rgb(TEXT_PRIMARY))
                    .child(title),
            )
            .child(self.render_input(
                "Name",
                &form.name,
                "e.g. Desarrollo",
                form.focused == FormField::Name,
                FormField::Name,
                cx,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(TEXT_MUTED))
                            .child("Transport"),
                    )
                    .child(self.kind_chip("WSL", TransportKind::Wsl, form.kind == TransportKind::Wsl, cx))
                    .child(self.kind_chip("SSH", TransportKind::Ssh, form.kind == TransportKind::Ssh, cx)),
            )
            .child(self.render_input(
                target_label,
                &form.target,
                target_placeholder,
                form.focused == FormField::Target,
                FormField::Target,
                cx,
            ))
            .when(form.kind == TransportKind::Ssh, |d| {
                let via_wsl = form.via_wsl;
                d.child(self.render_input(
                    "Remote WSL distro (Windows SSH only)",
                    &form.remote_wsl,
                    "none (Linux SSH)",
                    form.focused == FormField::RemoteWsl,
                    FormField::RemoteWsl,
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|panel, _: &MouseDownEvent, _, cx| {
                                if let Some(form) = &mut panel.form {
                                    form.via_wsl = !form.via_wsl;
                                    cx.notify();
                                }
                            }),
                        )
                        .child(
                            div()
                                .w(px(12.0))
                                .h(px(12.0))
                                .rounded(px(2.0))
                                .border_1()
                                .border_color(rgb(if via_wsl {
                                    FOCUS_COLOR
                                } else {
                                    BORDER_COLOR
                                }))
                                .bg(rgb(if via_wsl {
                                    FOCUS_COLOR
                                } else {
                                    SIDEBAR_COLOR
                                })),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(rgb(TEXT_COLOR))
                                .child("Use WSL ssh (reuse WSL ~/.ssh/config)"),
                        ),
                )
            })
            .child(self.render_input(
                "Daemon binary",
                &form.daemon_path,
                "trm-daemon",
                form.focused == FormField::DaemonPath,
                FormField::DaemonPath,
                cx,
            ))
            .child(self.render_input(
                "Socket (optional)",
                &form.socket,
                "default socket",
                form.focused == FormField::Socket,
                FormField::Socket,
                cx,
            ));

        let auto_connect = form.auto_connect;
        box_div = box_div.child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|panel, _: &MouseDownEvent, _, cx| {
                        if let Some(form) = &mut panel.form {
                            form.auto_connect = !form.auto_connect;
                            cx.notify();
                        }
                    }),
                )
                .child(
                    div()
                        .w(px(12.0))
                        .h(px(12.0))
                        .rounded(px(2.0))
                        .border_1()
                        .border_color(rgb(if auto_connect {
                            FOCUS_COLOR
                        } else {
                            BORDER_COLOR
                        }))
                        .bg(rgb(if auto_connect {
                            FOCUS_COLOR
                        } else {
                            SIDEBAR_COLOR
                        })),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(TEXT_COLOR))
                        .child("Connect automatically on startup"),
                ),
        );

        if let Some(err) = &form.error {
            box_div = box_div.child(
                div()
                    .text_size(px(11.0))
                    .text_color(rgb(DANGER_COLOR))
                    .child(err.clone()),
            );
        }

        box_div.child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(6.0))
                .pt(px(4.0))
                .child(small_button("Cancel").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|panel, _: &MouseDownEvent, _, cx| {
                        panel.form = None;
                        cx.notify();
                    }),
                ))
                .child(
                    small_button("Save")
                        .border_color(rgb(FOCUS_COLOR))
                        .text_color(rgb(TEXT_PRIMARY))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|panel, _: &MouseDownEvent, _, cx| {
                                panel.save_form(cx);
                            }),
                        ),
                ),
        )
    }

    fn kind_chip(
        &self,
        label: &'static str,
        kind: TransportKind,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .px(px(8.0))
            .h(px(20.0))
            .rounded(px(3.0))
            .border_1()
            .border_color(rgb(if selected { FOCUS_COLOR } else { BORDER_COLOR }))
            .bg(rgb(if selected {
                DIVIDER_COLOR
            } else {
                SIDEBAR_COLOR
            }))
            .flex()
            .items_center()
            .text_size(px(11.0))
            .text_color(rgb(if selected { TEXT_PRIMARY } else { TEXT_COLOR }))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |panel, _: &MouseDownEvent, _, cx| {
                    if let Some(form) = &mut panel.form {
                        form.kind = kind;
                        form.error = None;
                        cx.notify();
                    }
                }),
            )
            .child(label)
    }

    fn render_input(
        &self,
        label: &'static str,
        value: &str,
        placeholder: &'static str,
        focused: bool,
        field: FormField,
        cx: &mut Context<Self>,
    ) -> Div {
        let display = if value.is_empty() {
            placeholder.to_owned()
        } else {
            value.to_owned()
        };
        let color = if value.is_empty() {
            TEXT_MUTED
        } else {
            TEXT_PRIMARY
        };
        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(rgb(TEXT_MUTED))
                    .child(label),
            )
            .child(
                div()
                    .px(px(6.0))
                    .py(px(4.0))
                    .rounded(px(3.0))
                    .bg(rgb(SIDEBAR_COLOR))
                    .border_1()
                    .border_color(rgb(if focused { FOCUS_COLOR } else { BORDER_COLOR }))
                    .text_size(px(12.0))
                    .text_color(rgb(color))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |panel, _: &MouseDownEvent, window, cx| {
                            panel.focus.focus(window, cx);
                            if let Some(form) = &mut panel.form {
                                form.focused = field;
                                cx.notify();
                            }
                        }),
                    )
                    .child(display),
            )
    }

    fn render_entry(
        &self,
        entry: &DaemonEntry,
        can_remove: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let status = self.daemons.status_for(&entry.id);
        let is_connected_slot = status.is_some();
        let (dot_color, status_text, error_detail) = match status {
            Some(Status::Connected) => (COLOR_CONNECTED, "Connected", None),
            Some(Status::Connecting) => (COLOR_CONNECTING, "Connecting…", None),
            Some(Status::Failed(msg)) => (DANGER_COLOR, "Failed", Some(msg)),
            None => (TEXT_MUTED, "Disconnected", None),
        };
        let subtitle = match &entry.transport {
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
        };

        let id_connect = entry.id.clone();
        let id_reconnect = entry.id.clone();
        let id_remove = entry.id.clone();
        let entry_edit = entry.clone();

        let mut actions = div().flex().items_center().gap(px(4.0));
        if is_connected_slot {
            actions = actions
                .child(small_button("Reconnect").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |panel, _: &MouseDownEvent, _, cx| {
                        panel.daemons.reconnect(&id_reconnect);
                        cx.notify();
                    }),
                ))
                .child(small_button("Disconnect").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |panel, _: &MouseDownEvent, _, cx| {
                        panel.daemons.disconnect(&id_connect);
                        cx.notify();
                    }),
                ));
        } else {
            actions = actions.child(small_button("Connect").on_mouse_down(
                MouseButton::Left,
                cx.listener(move |panel, _: &MouseDownEvent, _, cx| {
                    panel.daemons.connect(&id_connect);
                    cx.notify();
                }),
            ));
        }
        actions = actions.child(small_button("Edit").on_mouse_down(
            MouseButton::Left,
            cx.listener(move |panel, _: &MouseDownEvent, window, cx| {
                panel.form = Some(DaemonForm::from_entry(&entry_edit));
                panel.focus.focus(window, cx);
                cx.notify();
            }),
        ));
        if can_remove {
            actions = actions.child(small_button("Remove").on_mouse_down(
                MouseButton::Left,
                cx.listener(move |panel, _: &MouseDownEvent, _, cx| {
                    if let Err(err) = panel.daemons.remove_entry(&id_remove) {
                        panel.error = Some(err.to_string());
                    } else {
                        panel.error = None;
                    }
                    cx.notify();
                }),
            ));
        }

        let mut card = div()
            .mx(px(8.0))
            .my(px(4.0))
            .p(px(8.0))
            .rounded(px(4.0))
            .bg(rgb(BAR_COLOR))
            .border_1()
            .border_color(rgb(BORDER_COLOR))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(div().w(px(8.0)).h(px(8.0)).rounded(px(4.0)).bg(rgb(dot_color)))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(rgb(TEXT_PRIMARY))
                                    .child(entry.name.clone()),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(TEXT_MUTED))
                            .child(status_text),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(rgb(TEXT_COLOR))
                    .child(subtitle),
            );

        if let Some(detail) = error_detail {
            card = card.child(
                div()
                    .text_size(px(11.0))
                    .text_color(rgb(DANGER_COLOR))
                    .child(detail),
            );
        }
        card.child(actions)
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
        let entity = cx.entity().downgrade();
        let add = Button::new("daemons-add")
            .icon(IconName::Plus)
            .xsmall()
            .ghost()
            .tooltip("Add daemon")
            .on_click(move |_, window, cx| {
                let _ = entity.update(cx, |panel, cx| {
                    panel.form = Some(DaemonForm::new_ssh());
                    panel.focus.focus(window, cx);
                    cx.notify();
                });
            });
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
        let warning = self.daemons.warning();
        let form = self.form.clone();
        let error = self.error.clone();

        let mut root = div()
            .id("daemons-panel")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .bg(rgb(SIDEBAR_COLOR))
            .flex()
            .flex_col()
            .overflow_y_scroll();

        if let Some(msg) = warning {
            root = root.child(
                div()
                    .mx(px(8.0))
                    .mt(px(8.0))
                    .text_size(px(11.0))
                    .text_color(rgb(COLOR_CONNECTING))
                    .child(msg),
            );
        }
        if let Some(msg) = error {
            root = root.child(
                div()
                    .mx(px(8.0))
                    .mt(px(8.0))
                    .text_size(px(11.0))
                    .text_color(rgb(DANGER_COLOR))
                    .child(msg),
            );
        }
        if let Some(form) = &form {
            root = root.child(self.render_form(form, cx));
        }
        for entry in &entries {
            root = root.child(self.render_entry(entry, can_remove, cx));
        }
        root
    }
}
