//! Dockable Daemons panel: configure WSL and SSH `trm-daemon` connections.

use gpui_kit::{
    App, Context, Div, EventEmitter, FocusHandle, Focusable, IntoElement, KeyDownEvent, Render,
    SharedString, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        alert::Alert,
        button::{Button, ButtonVariants as _},
        dock::{BasePanel, Panel, PanelEvent},
        empty::{Empty, EmptyContent},
        scroll::ScrollableElement as _,
        tooltip::Tooltip,
    },
    div,
    prelude::{
        FluentBuilder as _, InteractiveElement as _, ParentElement as _,
        StatefulInteractiveElement as _, Styled as _,
    },
    px,
};

use super::{
    catalogue::DAEMONS_PANEL_NAME,
    controls::{
        connection_status, empty_state, icon_button, keep_control_keys, text_button,
    },
    daemon_form::DaemonForm,
    tool_panel::ToolPanel,
};
use crate::{
    client::{Handle, Status},
    daemons::{DaemonEntry, DaemonId, DaemonManager, DaemonTransport, credential_url},
};

/// Lists the fingerprints of the host keys of the computer it runs in.
const SHOW_HOST_KEYS: &str = "ssh-keyscan localhost | ssh-keygen -lf -";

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
        let has_password = entry.is_some_and(|entry| self.daemons.has_password(&entry.id));
        let form = DaemonForm::new(entry, has_password, window, cx);
        form.name.update(cx, |name, cx| name.focus(window, cx));
        self.form = Some(form);
        cx.notify();
    }

    pub fn close_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.form = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Applies `edit` to the open form, whose last error no longer holds.
    pub fn edit_form(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut DaemonForm)) {
        if let Some(form) = &mut self.form {
            edit(form);
            form.error = None;
            cx.notify();
        }
    }

    pub fn save_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.form else {
            return;
        };
        let saved = form
            .build_entry(&self.daemons.entries(), cx)
            .and_then(|(entry, password)| {
                if form.is_new() {
                    self.daemons.add_entry(entry.clone(), password.clone())
                } else {
                    self.daemons.update_entry(entry.clone(), password.clone())
                }
                .map(|()| (entry, password))
                .map_err(|err| err.to_string().into())
            });
        match saved {
            Ok((entry, password)) => {
                self.error = None;
                self.close_form(window, cx);
                self.store_password(&entry, password, cx);
            }
            Err(err) => {
                form.error = Some(err);
                cx.notify();
            }
        }
    }

    /// Leaves in the system's credential store what `entry` needs to connect the next time.
    fn store_password(
        &self,
        entry: &DaemonEntry,
        password: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let url = credential_url(&entry.id);
        let stored = match (entry.transport.password_user(), password) {
            (Some(user), Some(password)) => cx.write_credentials(&url, user, password.as_bytes()),
            // The one it had is still good.
            (Some(_), None) => return,
            (None, _) => return forget_password(&entry.id, cx),
        };
        cx.spawn(async move |panel, cx| {
            if let Err(err) = stored.await {
                let _ = panel.update(cx, |panel, cx| {
                    panel.error = Some(
                        format!("the password works until trm closes, but was not saved: {err}")
                            .into(),
                    );
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn remove_entry(&mut self, id: &DaemonId, cx: &mut Context<Self>) {
        match self.daemons.remove_entry(id) {
            Ok(()) => {
                self.error = None;
                forget_password(id, cx);
            }
            Err(err) => self.error = Some(err.to_string().into()),
        }
        cx.notify();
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
            // Without accepting its key first, another attempt ends the same way.
            let blocked = self.daemons.unknown_host_key(&entry.id).is_some();
            connection = connection
                .when(!blocked, |this| {
                    this.child(if failed { reconnect } else { reconnect.ghost() })
                })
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
                                    panel.remove_entry(&removed, cx);
                                }),
                            ),
                        )
                    }),
            )
    }

    /// The question `ssh` asks the first time it reaches a computer.
    fn render_unknown_key(
        &self,
        entry: &DaemonEntry,
        key: String,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = cx.theme();
        let id = entry.id.clone();
        let trusted = key.clone();
        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child("First connection. This is the key of that computer:")
            .child(div().text_color(theme.warning).child(key))
            .child(
                div()
                    .text_color(theme.muted_foreground)
                    .child(format!("If you want to be sure it is the right one, run there: {SHOW_HOST_KEYS}")),
            )
            .child(
                div().flex().child(
                    text_button("trust", "Trust it")
                        .primary()
                        .on_click(cx.listener(move |panel, _, _, cx| {
                            panel.daemons.trust_and_connect(&id, trusted.clone());
                            cx.notify();
                        })),
                ),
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
        let unknown_key = self.daemons.unknown_host_key(&entry.id);
        let theme = cx.theme();
        let danger = theme.danger;
        let place: SharedString = match &entry.transport {
            DaemonTransport::Wsl { distro, .. } => match distro {
                Some(d) if !d.is_empty() => format!("WSL · {d}"),
                _ => "WSL · default".to_owned(),
            },
            DaemonTransport::Ssh {
                server, wsl_distro, ..
            } => {
                let user = server.user.as_ref().map(|user| format!("{user}@"));
                let port = server.port.map(|port| format!(":{port}"));
                let distro = wsl_distro.as_ref().map(|distro| format!(" ({distro})"));
                format!(
                    "SSH · {}{}{}{}",
                    user.unwrap_or_default(),
                    server.host,
                    port.unwrap_or_default(),
                    distro.unwrap_or_default()
                )
            }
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
            .children(match (status.as_ref(), unknown_key) {
                (_, Some(key)) => Some(self.render_unknown_key(entry, key, cx)),
                (Some(Status::Failed(message)), None) => {
                    Some(div().text_color(danger).child(message.clone()))
                }
                _ => None,
            })
            .child(self.render_actions(entry, status.as_ref(), can_remove, cx))
    }

    fn render_empty(cx: &mut Context<Self>) -> Empty {
        empty_state(
            "No daemons",
            "Add the PC or server where trm-daemon runs.",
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

/// Removes the saved password of a daemon that no longer needs one. Most never had it, which the
/// store reports as an error like any other.
fn forget_password(id: &DaemonId, cx: &App) {
    cx.delete_credentials(&credential_url(id)).detach();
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
        let form = self.form.as_ref().map(|form| form.render(cx));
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
    use gpui_kit::{
        AppContext as _, TestAppContext, VisualTestContext, component::Root, size,
        test::TestWindowExt as _,
    };

    use super::*;
    use crate::transport::SshAuth;
    use crate::workbench::controls::test_support::{assert_fit, click, is_shown};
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

    /// The panel in the narrowest dock, with room for the whole form.
    fn open_panel(
        handle: Handle,
        cx: &mut TestAppContext,
    ) -> (DaemonManager, &mut VisualTestContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(cx);
        });
        let daemons = DaemonManager::single_for_test(handle);
        let shown = daemons.clone();
        let (_, cx) = cx.add_window_view(|window, cx| {
            let panel = cx.new(|cx| DaemonsPanel::new(shown, cx));
            Root::new(panel, window, cx)
        });
        cx.simulate_resize(size(px(MIN_DOCK_EXTENT), px(4000.0)));
        cx.run_until_parked();
        (daemons, cx)
    }

    #[gpui_kit::test]
    fn a_daemon_is_edited_to_sign_in_with_a_password_or_a_key(cx: &mut TestAppContext) {
        let (daemons, cx) = open_panel(Handle::disconnected_for_test(), cx);
        let entry = || daemons.entries().remove(0);

        // Not connected, so that saving does not start any `ssh.exe`.
        daemons.disconnect(&entry().id);
        click(cx, "edit");
        assert!(!is_shown(cx, "daemon-with-password"));
        click(cx, "daemon-other-computer");
        for id in ["daemon-steps", "daemon-advanced"] {
            click(cx, id);
        }
        assert_fit(
            cx,
            [
                "daemon-this-pc".into(),
                "daemon-other-computer".into(),
                "daemon-with-password".into(),
                "daemon-with-key".into(),
                "daemon-steps".into(),
                "daemon-advanced".into(),
                "daemon-cancel".into(),
                "daemon-save".into(),
                ("daemon-step-copy", 0usize).into(),
            ],
        );

        // Something is missing: the form stays open and nothing changes.
        click(cx, "daemon-save");
        assert!(is_shown(cx, "daemon-save"));
        assert_eq!(entry().transport.kind_label(), "WSL");

        // The name has the keyboard; the address and then the ways to sign in come after it.
        cx.simulate_keystrokes("tab tab tab");
        cx.simulate_input("ana@192.168.0.53");
        click(cx, "daemon-save");
        assert!(is_shown(cx, "daemon-save"), "the password is missing");
        cx.simulate_keystrokes("tab tab tab tab");
        cx.simulate_input(" s3cret ");
        click(cx, "daemon-save");
        assert!(!is_shown(cx, "daemon-save"));
        assert_eq!(entry().transport.password_user(), Some("ana"));
        assert!(daemons.has_password(&entry().id));

        click(cx, "edit");
        click(cx, "daemon-with-key");
        click(cx, "daemon-via-wsl");
        click(cx, "daemon-save");
        assert!(!daemons.has_password(&entry().id));
        let DaemonTransport::Ssh { server, .. } = entry().transport else {
            panic!("it is not SSH");
        };
        assert_eq!(server.host, "192.168.0.53");
        assert_eq!(server.auth, SshAuth::Key { via_wsl: true });
    }

    #[gpui_kit::test]
    fn an_unknown_computer_is_trusted_only_with_its_button(cx: &mut TestAppContext) {
        let (_, cx) = open_panel(Handle::unknown_key_for_test("SHA256:abc"), cx);
        assert_fit(cx, ["trust".into()]);
        let (_, cx) = open_panel(Handle::disconnected_for_test(), cx);
        assert!(!is_shown(cx, "trust"));
    }
}
