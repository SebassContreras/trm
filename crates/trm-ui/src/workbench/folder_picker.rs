//! Folder picker used to add a project on any daemon, local WSL or SSH.
//!
//! The daemon lists the directories, so every host is browsed the same way.

use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, IntoElement, Render, Subscription, Task, Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
    },
    div,
    prelude::{
        InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _, Styled as _,
    },
    px,
};

use super::floating_panel::FloatingPanel;
use crate::{
    client::{DirListing, Handle},
    daemons::DaemonTransport,
    wsl_path::{self, WindowsPathKind},
};

const LIST_HEIGHT: f32 = 320.0;
/// Where WSL mounts the Windows drives.
const WINDOWS_DRIVES: &str = "/mnt";

/// Opens the picker over the window; the chosen folder is added as a project on `handle`.
pub fn open(
    handle: Handle,
    daemon_name: &str,
    transport: &DaemonTransport,
    window: &mut Window,
    cx: &mut App,
) {
    let host = Host::of(transport);
    let picker = cx.new(|cx| FolderPicker::new(handle, host, window, cx));
    let focus = picker.read(cx).path.read(cx).focus_handle(cx);
    FloatingPanel::new(format!("Open folder on {daemon_name}")).open(picker, focus, window, cx);
}

/// What paths the daemon's host understands.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Host {
    Linux,
    /// A WSL distro, by name when known, which also accepts Windows paths.
    Wsl { distro: Option<String> },
}

/// A typed path, resolved for its host.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    Linux(String),
    /// A Windows drive path that only the daemon can translate reliably.
    Drive(String),
}

impl Host {
    fn of(transport: &DaemonTransport) -> Self {
        match transport {
            DaemonTransport::Wsl { distro, .. } => Self::Wsl {
                distro: distro.clone(),
            },
            DaemonTransport::Ssh {
                wsl_distro: Some(distro),
                ..
            } => Self::Wsl {
                distro: Some(distro.clone()),
            },
            DaemonTransport::Ssh { .. } => Self::Linux,
        }
    }

    fn resolve(&self, typed: &str) -> Result<Target, String> {
        let typed = typed.trim();
        if typed.starts_with('/') {
            return Ok(Target::Linux(typed.to_owned()));
        }
        let Self::Wsl { distro } = self else {
            return Err("Enter an absolute path, such as /home.".to_owned());
        };
        match wsl_path::classify(typed, distro.as_deref()) {
            WindowsPathKind::WslLinux(path) => Ok(Target::Linux(path)),
            WindowsPathKind::DrivePath(path) => Ok(Target::Drive(path)),
            WindowsPathKind::OtherDistro(other) => {
                Err(format!("{other} is not the WSL distro of this daemon."))
            }
            WindowsPathKind::Unsupported(_) => {
                Err("Enter an absolute path, such as /home or C:\\code.".to_owned())
            }
        }
    }
}

struct FolderPicker {
    handle: Handle,
    host: Host,
    path: Entity<InputState>,
    listing: Option<DirListing>,
    error: Option<String>,
    /// The listing being fetched; replacing it supersedes the previous one.
    loading: Option<Task<()>>,
    _path_events: Subscription,
}

impl FolderPicker {
    fn new(handle: Handle, host: Host, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let path = cx.new(|cx| InputState::new(window, cx).placeholder("Folder path"));
        let events = cx.subscribe_in(&path, window, |this, _, event: &InputEvent, window, cx| {
            match event {
                InputEvent::PressEnter { .. } => this.browse_typed(window, cx),
                InputEvent::Change => cx.notify(),
                InputEvent::Focus | InputEvent::Blur => {}
            }
        });
        let mut this = Self {
            handle,
            host,
            path,
            listing: None,
            error: None,
            loading: None,
            _path_events: events,
        };
        this.browse(None, window, cx);
        this
    }

    fn typed(&self, cx: &App) -> String {
        self.path.read(cx).value().trim().to_owned()
    }

    /// Lists `path` (`None` = home directory).
    fn browse(&mut self, path: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        let handle = self.handle.clone();
        self.loading = Some(cx.spawn_in(window, async move |this, cx| {
            let result = handle.browse_dirs(path).await;
            // The picker may have been closed meanwhile.
            let _ = this.update_in(cx, |this, window, cx| this.show(result, window, cx));
        }));
        cx.notify();
    }

    fn show(
        &mut self,
        result: Result<DirListing, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.loading = None;
        match result {
            Ok(listing) => {
                let path = listing.path.clone();
                self.path
                    .update(cx, |input, cx| input.set_value(path, window, cx));
                self.listing = Some(listing);
            }
            Err(error) => self.error = Some(error),
        }
        cx.notify();
    }

    fn browse_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.typed(cx);
        if typed.is_empty() {
            return self.browse(None, window, cx);
        }
        match self.host.resolve(&typed) {
            Ok(Target::Linux(path)) => self.browse(Some(path), window, cx),
            Ok(Target::Drive(path)) => {
                self.browse(wsl_path::drive_mount_path(&path), window, cx);
            }
            Err(error) => {
                self.error = Some(error);
                cx.notify();
            }
        }
    }

    fn open_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.host.resolve(&self.typed(cx)) {
            Ok(Target::Linux(path)) => {
                if self.host != Host::Linux && wsl_path::is_windows_drive_mount(&path) {
                    self.handle.set_notice(wsl_path::DRIVE_MOUNT_NOTICE.to_owned());
                }
                self.handle
                    .new_project(wsl_path::folder_name(&path), path);
                window.close_dialog(cx);
            }
            Ok(Target::Drive(path)) => {
                self.handle.resolve_windows_path(path);
                window.close_dialog(cx);
            }
            Err(error) => {
                self.error = Some(error);
                cx.notify();
            }
        }
    }

    fn shortcut(
        &self,
        id: &'static str,
        label: &'static str,
        path: Option<&'static str>,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .label(label)
            .small()
            .ghost()
            .on_click(cx.listener(move |this, _, window, cx| {
                this.browse(path.map(str::to_owned), window, cx);
            }))
    }

    fn folder_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = div()
            .id("folder-picker-list")
            .h(px(LIST_HEIGHT))
            .p(px(4.0))
            .border_1()
            .border_color(cx.theme().border)
            .rounded(cx.theme().radius)
            .overflow_y_scroll()
            .flex()
            .flex_col();
        let message = match &self.listing {
            None if self.loading.is_some() => Some("Loading folders…"),
            Some(listing) if listing.entries.is_empty() => Some("No subfolders here."),
            _ => None,
        };
        if let Some(message) = message {
            list = list.child(
                div()
                    .p(px(8.0))
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(message),
            );
        }
        let Some(listing) = &self.listing else {
            return list;
        };
        list.children(listing.entries.iter().enumerate().map(|(ix, name)| {
            let path = join(&listing.path, name);
            Button::new(("folder", ix))
                .small()
                .ghost()
                .w_full()
                .accessibility_label(name.clone())
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            Icon::new(IconName::Folder)
                                .small()
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(div().flex_1().min_w(px(0.0)).truncate().child(name.clone())),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.browse(Some(path.clone()), window, cx);
                }))
        }))
    }
}

impl Render for FolderPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let parent = self.listing.as_ref().and_then(|l| l.parent.clone());
        let nothing_typed = self.typed(cx).is_empty();
        let mut shortcuts = div()
            .flex()
            .gap(px(4.0))
            .child(self.shortcut("folder-home", "Home", None, cx))
            .child(self.shortcut("folder-root", "Root", Some("/"), cx));
        if self.host != Host::Linux {
            shortcuts = shortcuts.child(self.shortcut(
                "folder-drives",
                "Windows drives",
                Some(WINDOWS_DRIVES),
                cx,
            ));
        }

        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        Button::new("folder-up")
                            .icon(IconName::ArrowUp)
                            .ghost()
                            .tooltip("Parent folder")
                            .disabled(parent.is_none())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.browse(parent.clone(), window, cx);
                            })),
                    )
                    .child(div().flex_1().min_w(px(0.0)).child(Input::new(&self.path)))
                    .child(
                        Button::new("folder-go")
                            .label("Go")
                            .loading(self.loading.is_some())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.browse_typed(window, cx);
                            })),
                    ),
            )
            .child(shortcuts)
            .child(self.folder_list(cx))
            .children(self.error.clone().map(|error| {
                div()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(error)
            }))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        Button::new("folder-cancel")
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("folder-open")
                            .label("Open folder")
                            .primary()
                            .disabled(nothing_typed)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_folder(window, cx);
                            })),
                    ),
            )
    }
}

fn join(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

#[cfg(test)]
mod tests {
    use gpui_kit::{TestAppContext, component::Root};
    use trm_proto::{ClientMessage, ProtocolError, ServerMessage};

    use super::*;
    use crate::client::TestDaemon;

    struct Empty;

    impl Render for Empty {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    fn wsl() -> DaemonTransport {
        DaemonTransport::Wsl {
            distro: Some("Ubuntu".to_owned()),
            daemon_path: "trm-daemon".to_owned(),
            socket: None,
        }
    }

    fn listed(path: &str, entries: &[&str]) -> ServerMessage {
        ServerMessage::DirsListed {
            path: path.to_owned(),
            parent: Some("/".to_owned()),
            entries: entries.iter().map(|&e| e.to_owned()).collect(),
        }
    }

    #[test]
    fn paths_resolve_according_to_the_host() {
        let host = Host::of(&wsl());
        let linux = |p: &str| Ok(Target::Linux(p.to_owned()));
        assert_eq!(host.resolve(" / "), linux("/"));
        assert_eq!(
            host.resolve(r"\\wsl.localhost\Ubuntu\home\dev"),
            linux("/home/dev")
        );
        assert_eq!(
            host.resolve(r"C:\code"),
            Ok(Target::Drive(r"C:\code".to_owned()))
        );
        assert!(host.resolve(r"\\wsl$\Debian\home").is_err());
        assert!(host.resolve("code").is_err());
        assert_eq!(Host::Linux.resolve("/srv"), linux("/srv"));
        assert!(Host::Linux.resolve(r"C:\code").is_err());
        assert_eq!(join("/", "home"), "/home");
        assert_eq!(join("/home", "dev"), "/home/dev");
    }

    #[gpui_kit::test]
    fn picker_floats_browses_by_keyboard_reports_errors_and_adds_the_project(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let daemon = TestDaemon::new();
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|_| Empty);
            Root::new(view, window, cx)
        });
        let picker = cx.update(|window, cx| {
            let host = Host::of(&wsl());
            let picker = cx.new(|cx| FolderPicker::new(daemon.handle(), host, window, cx));
            let focus = picker.read(cx).path.read(cx).focus_handle(cx);
            FloatingPanel::new("Open folder").open(picker.clone(), focus, window, cx);
            picker
        });
        cx.run_until_parked();
        cx.update(|window, cx| assert!(window.has_active_dialog(cx)));
        assert_eq!(
            daemon.next_request(),
            Some(ClientMessage::BrowseDirs { path: None })
        );

        daemon.answer(listed("/home", &["dev"]));
        cx.run_until_parked();
        picker.read_with(cx, |p, cx| assert_eq!(p.typed(cx), "/home"));

        // The path field has the keyboard, and Enter browses without closing the panel.
        cx.simulate_input("/x");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.update(|window, cx| assert!(window.has_active_dialog(cx)));
        assert_eq!(
            daemon.next_request(),
            Some(ClientMessage::BrowseDirs {
                path: Some("/home/x".to_owned())
            })
        );
        daemon.answer(ServerMessage::Error(ProtocolError::FsNotFound {
            path: "/home/x".to_owned(),
        }));
        cx.run_until_parked();
        picker.read_with(cx, |p, _| {
            assert!(p.error.is_some());
            assert!(p.loading.is_none());
        });

        cx.update(|window, cx| {
            picker.update(cx, |p, cx| {
                p.browse(Some("/home/dev".to_owned()), window, cx);
            });
        });
        cx.run_until_parked();
        daemon.next_request();
        daemon.answer(listed("/home/dev", &[]));
        cx.run_until_parked();
        cx.update(|window, cx| {
            picker.update(cx, |p, cx| p.open_folder(window, cx));
            assert!(!window.has_active_dialog(cx));
        });
        assert_eq!(
            daemon.next_request(),
            Some(ClientMessage::CreateProject {
                name: "dev".to_owned(),
                root: "/home/dev".to_owned()
            })
        );
    }

    #[gpui_kit::test]
    fn escape_closes_the_floating_panel(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let daemon = TestDaemon::new();
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|_| Empty);
            Root::new(view, window, cx)
        });
        cx.update(|window, cx| open(daemon.handle(), "Workstation", &wsl(), window, cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        cx.update(|window, cx| assert!(!window.has_active_dialog(cx)));
    }
}
