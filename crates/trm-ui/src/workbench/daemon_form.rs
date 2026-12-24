//! Form of the Daemons panel: where a daemon runs and how to sign in there.

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, FocusHandle, IntoElement as _,
    SharedString, Subscription, Window,
    component::{
        ActiveTheme as _, FocusTrapElement as _, Sizable as _,
        alert::Alert,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        clipboard::Clipboard,
        form::{Field, field, v_form},
        input::{Input, InputEvent, InputState},
        radio::Radio,
    },
    div,
    prelude::{FluentBuilder as _, ParentElement as _, Styled as _},
    px, rems,
};

use super::{
    controls::{button_row, disclosure_icon, row_button},
    daemon_steps::{self, Step},
    daemons_panel::DaemonsPanel,
};
use crate::{
    daemons::{DaemonEntry, DaemonId, DaemonTransport, slug_for_name},
    transport::{SshAuth, SshServer},
};

const DEFAULT_DAEMON_PATH: &str = "trm-daemon";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    ThisPc,
    OtherComputer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignIn {
    Password,
    Key,
}

pub struct DaemonForm {
    editing_id: Option<DaemonId>,
    place: Place,
    sign_in: SignIn,
    pub name: Entity<InputState>,
    distro: Entity<InputState>,
    host: Entity<InputState>,
    user: Entity<InputState>,
    password: Entity<InputState>,
    port: Entity<InputState>,
    remote_wsl: Entity<InputState>,
    daemon_path: Entity<InputState>,
    socket: Entity<InputState>,
    via_wsl: bool,
    auto_connect: bool,
    show_steps: bool,
    show_advanced: bool,
    pub error: Option<SharedString>,
    /// Holds Tab inside the form, so that it cannot wander into the terminal.
    pub focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl DaemonForm {
    /// The form for `entry`, or for a new daemon in another computer.
    pub fn new(
        entry: Option<&DaemonEntry>,
        has_password: bool,
        window: &mut Window,
        cx: &mut Context<DaemonsPanel>,
    ) -> Self {
        let transport = entry.map(|e| &e.transport);
        let (distro, server, remote_wsl) = match transport {
            Some(DaemonTransport::Wsl { distro, .. }) => (distro.clone(), None, None),
            Some(DaemonTransport::Ssh {
                server, wsl_distro, ..
            }) => (None, Some(server), wsl_distro.clone()),
            None => (None, None, None),
        };
        let place = match transport {
            Some(DaemonTransport::Wsl { .. }) => Place::ThisPc,
            Some(DaemonTransport::Ssh { .. }) | None => Place::OtherComputer,
        };
        let (sign_in, via_wsl) = match server.map(|s| s.auth) {
            Some(SshAuth::Key { via_wsl }) => (SignIn::Key, via_wsl),
            Some(SshAuth::Password) | None => (SignIn::Password, false),
        };
        let port = server.and_then(|s| s.port).map(|port| port.to_string());
        let daemon_path = transport.map_or(DEFAULT_DAEMON_PATH, DaemonTransport::daemon_path);
        let socket = transport.and_then(DaemonTransport::socket);
        let show_advanced = port.is_some()
            || remote_wsl.is_some()
            || socket.is_some()
            || daemon_path != DEFAULT_DAEMON_PATH;

        let mut subscriptions = Vec::new();
        let mut input = |placeholder: &'static str, value: Option<&str>| {
            let value = value.unwrap_or_default().to_owned();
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
        let name = input("e.g. Office PC", entry.map(|e| e.name.as_str()));
        let distro = input("default distro", distro.as_deref());
        let host = input("192.168.1.20", server.map(|s| s.host.as_str()));
        let user = input("e.g. ana", server.and_then(|s| s.user.as_deref()));
        let password = input(if has_password { "unchanged" } else { "" }, None);
        let port = input("22", port.as_deref());
        let remote_wsl = input("none", remote_wsl.as_deref());
        let daemon_path = input(DEFAULT_DAEMON_PATH, Some(daemon_path));
        let socket = input("default socket", socket);
        password.update(cx, |password, cx| password.set_masked(true, window, cx));
        Self {
            editing_id: entry.map(|e| e.id.clone()),
            place,
            sign_in,
            name,
            distro,
            host,
            user,
            password,
            port,
            remote_wsl,
            daemon_path,
            socket,
            via_wsl,
            auto_connect: entry.is_none_or(|e| e.auto_connect),
            show_steps: false,
            show_advanced,
            error: None,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    pub fn is_new(&self) -> bool {
        self.editing_id.is_none()
    }

    /// The entry as filled in, and the password if one was typed.
    pub fn build_entry(
        &mut self,
        existing: &[DaemonEntry],
        cx: &App,
    ) -> Result<(DaemonEntry, Option<String>), SharedString> {
        let optional = |input| Some(text(input, cx)).filter(|value| !value.is_empty());
        let name = text(&self.name, cx);
        let id = self
            .editing_id
            .clone()
            .unwrap_or_else(|| slug_for_name(&name, existing));
        let daemon_path = text(&self.daemon_path, cx);
        let socket = optional(&self.socket);
        let mut password = None;
        let transport = match self.place {
            Place::ThisPc => DaemonTransport::Wsl {
                distro: optional(&self.distro),
                daemon_path,
                socket,
            },
            Place::OtherComputer => {
                let (host, user) = self.account(cx);
                if host.is_empty() {
                    return Err("enter the address of the other computer".into());
                }
                let user = Some(user).filter(|user| !user.is_empty());
                if self.sign_in == SignIn::Password {
                    if user.is_none() {
                        return Err("enter the user of your account on the other computer".into());
                    }
                    // As typed: spaces may be part of it.
                    password = Some(self.password.read(cx).value().to_string())
                        .filter(|password| !password.is_empty());
                }
                let port = match optional(&self.port).map(|port| port.parse::<u16>()) {
                    None => None,
                    Some(Ok(port)) if port > 0 => Some(port),
                    Some(_) => {
                        self.show_advanced = true;
                        return Err("the port must be a number from 1 to 65535".into());
                    }
                };
                DaemonTransport::Ssh {
                    server: SshServer {
                        host,
                        user,
                        port,
                        auth: match self.sign_in {
                            SignIn::Password => SshAuth::Password,
                            SignIn::Key => SshAuth::Key {
                                via_wsl: self.via_wsl,
                            },
                        },
                    },
                    wsl_distro: optional(&self.remote_wsl),
                    daemon_path,
                    socket,
                }
            }
        };
        let entry = DaemonEntry {
            id,
            name,
            transport,
            auto_connect: self.auto_connect,
        };
        Ok((entry, password))
    }

    /// Host and user. `user@host` pasted as the address fills both.
    fn account(&self, cx: &App) -> (String, String) {
        let host = text(&self.host, cx);
        let user = text(&self.user, cx);
        match host.rsplit_once('@') {
            Some((pasted, host)) if user.is_empty() => (host.to_owned(), pasted.to_owned()),
            Some((_, host)) => (host.to_owned(), user),
            None => (host, user),
        }
    }

    pub fn render(&self, cx: &mut Context<DaemonsPanel>) -> AnyElement {
        let (title, save) = if self.is_new() {
            ("Add daemon", "Add daemon")
        } else {
            ("Edit daemon", "Save changes")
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
            .child(self.render_connection(cx))
            .child(self.render_steps(cx))
            .child(self.render_advanced(cx))
            .child(checkbox(
                "daemon-auto-connect",
                "Connect automatically on startup",
                self.auto_connect,
                |form, checked| form.auto_connect = checked,
                cx,
            ))
            .children(
                self.error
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
            .focus_trap("daemon-form", &self.focus)
            .into_any_element()
    }

    /// What everybody has to fill in, which depends on where the daemon is.
    fn render_connection(&self, cx: &mut Context<DaemonsPanel>) -> AnyElement {
        let places = choices("Where does trm-daemon run?")
            .child(choice(
                "daemon-this-pc",
                "This PC",
                "In WSL. There is usually nothing else to fill in.",
                self.place == Place::ThisPc,
                |form| form.place = Place::ThisPc,
                cx,
            ))
            .child(choice(
                "daemon-other-computer",
                "Another computer",
                "On your network or a server, over SSH.",
                self.place == Place::OtherComputer,
                |form| form.place = Place::OtherComputer,
                cx,
            ));
        let form = v_form()
            .label_text_size(rems(0.75))
            .child(text_field("Name", &self.name).description("How you want to see it here."))
            .child(places);
        if self.place == Place::ThisPc {
            return form
                .child(text_field("WSL distro (optional)", &self.distro))
                .into_any_element();
        }

        let with_key = self.sign_in == SignIn::Key;
        let sign_in = choices("How do you sign in there?")
            .child(choice(
                "daemon-with-password",
                "User and password",
                "The ones you use to log in to that computer.",
                !with_key,
                |form| form.sign_in = SignIn::Password,
                cx,
            ))
            .child(choice(
                "daemon-with-key",
                "SSH key",
                "Safer, with no password. The key has to be authorized there first.",
                with_key,
                |form| form.sign_in = SignIn::Key,
                cx,
            ));
        form.child(text_field("Address", &self.host).description(if with_key {
            "Its IP or name, or an alias of ~/.ssh/config."
        } else {
            "Its IP or name on the network."
        }))
        .child(sign_in)
        .child(if with_key {
            text_field("User (optional)", &self.user)
                .description("Empty uses the one in ~/.ssh/config, or your Windows user.")
        } else {
            text_field("User", &self.user)
                .description("Your Linux user there, also when it is a WSL.")
        })
        .when(!with_key, |form| {
            form.child(
                field()
                    .label("Password")
                    .child(
                        Input::new(&self.password)
                            .small()
                            .mask_toggle()
                            .aria_label("Password"),
                    )
                    .description("Saved in the Windows Credential Manager."),
            )
        })
        .when(with_key, |form| {
            form.child(field().label_indent(false).child(checkbox(
                "daemon-via-wsl",
                "Use the keys and ~/.ssh/config of WSL instead of the ones of Windows",
                self.via_wsl,
                |form, checked| form.via_wsl = checked,
                cx,
            )))
        })
        .into_any_element()
    }

    fn render_steps(&self, cx: &mut Context<DaemonsPanel>) -> AnyElement {
        let steps = self.show_steps.then(|| match self.place {
            Place::ThisPc => daemon_steps::wsl(),
            Place::OtherComputer => {
                let (host, user) = self.account(cx);
                let port = text(&self.port, cx);
                daemon_steps::ssh(&host, &user, &port, self.sign_in == SignIn::Key)
            }
        });
        let steps: Vec<_> = steps
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(index, step)| render_step(index, step, cx))
            .collect();
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(disclosure(
                "daemon-steps",
                match self.place {
                    Place::ThisPc => "How to install it",
                    Place::OtherComputer => "How to prepare the other computer",
                },
                self.show_steps,
                |form| form.show_steps = !form.show_steps,
                cx,
            ))
            .children(steps)
            .into_any_element()
    }

    fn render_advanced(&self, cx: &mut Context<DaemonsPanel>) -> AnyElement {
        let fields = self.show_advanced.then(|| {
            v_form()
                .label_text_size(rems(0.75))
                .when(self.place == Place::OtherComputer, |form| {
                    form.child(text_field("SSH port", &self.port)).child(
                        text_field("WSL distro there", &self.remote_wsl).description(
                            "Only if you sign in to Windows itself, and not to its WSL.",
                        ),
                    )
                })
                .child(
                    text_field("Daemon binary", &self.daemon_path)
                        .description("A full path if it is not in ~/.local/bin or ~/.cargo/bin."),
                )
                .child(text_field("Socket (optional)", &self.socket))
        });
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(disclosure(
                "daemon-advanced",
                "Advanced",
                self.show_advanced,
                |form| form.show_advanced = !form.show_advanced,
                cx,
            ))
            .children(fields)
            .into_any_element()
    }
}

fn text(input: &Entity<InputState>, cx: &App) -> String {
    input.read(cx).value().trim().to_owned()
}

fn text_field(label: &'static str, input: &Entity<InputState>) -> Field {
    field()
        .label(label)
        .child(Input::new(input).small().aria_label(label))
}

/// A question answered with one of its `choice`s.
fn choices(label: &'static str) -> Field {
    field().label(label)
}

fn choice(
    id: &'static str,
    label: &'static str,
    explanation: &'static str,
    checked: bool,
    choose: fn(&mut DaemonForm),
    cx: &mut Context<DaemonsPanel>,
) -> Radio {
    Radio::new(id)
        .label(label)
        .small()
        .text_xs()
        .w_full()
        .py(px(4.0))
        .checked(checked)
        .on_change(cx.listener(move |panel, _, _, cx| panel.edit_form(cx, choose)))
        .child(
            // The kit gives the text the whole width, without taking away the circle and its gap.
            div()
                .pr(px(24.0))
                .text_color(cx.theme().muted_foreground)
                .child(explanation),
        )
}

fn checkbox(
    id: &'static str,
    label: &'static str,
    checked: bool,
    set: fn(&mut DaemonForm, bool),
    cx: &mut Context<DaemonsPanel>,
) -> Checkbox {
    Checkbox::new(id)
        .label(label)
        .small()
        .text_xs()
        .checked(checked)
        .on_change(cx.listener(move |panel, checked: &bool, _, cx| {
            panel.edit_form(cx, |form| set(form, *checked));
        }))
}

fn disclosure(
    id: &'static str,
    label: &'static str,
    open: bool,
    toggle: fn(&mut DaemonForm),
    cx: &mut Context<DaemonsPanel>,
) -> AnyElement {
    row_button(id)
        .accessibility_label(label)
        .on_click(cx.listener(move |panel, _, _, cx| panel.edit_form(cx, toggle)))
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .gap(px(4.0))
                .child(disclosure_icon(open))
                .child(div().flex_1().min_w(px(0.0)).truncate().child(label)),
        )
        .into_any_element()
}

fn render_step(index: usize, step: Step, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let command = step.command.map(|command| {
        div()
            .flex()
            .items_start()
            .gap(px(4.0))
            .p(px(4.0))
            .rounded(theme.radius)
            .bg(theme.background)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .py(px(4.0))
                    .child(command.clone()),
            )
            .child(
                Clipboard::new(ElementId::from(("daemon-step-copy", index)))
                    .small()
                    .tooltip("Copy command")
                    .value(command),
            )
    });
    div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .text_xs()
        .child(div().text_color(theme.muted_foreground).child(format!(
            "{}. {}",
            index + 1,
            step.text
        )))
        .children(command)
        .into_any_element()
}
