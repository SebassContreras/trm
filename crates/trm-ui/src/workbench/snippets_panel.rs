//! Dockable Prompts and Commands panels: reusable texts that go into the focused pane.

use std::{rc::Rc, time::Duration};

use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, EventEmitter, FocusHandle,
    Focusable, IntoElement, KeyDownEvent, Render, SharedString, Subscription, WeakEntity, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, FocusTrapElement as _, Icon, Sizable as _,
        alert::Alert,
        button::{Button, ButtonVariants as _},
        dock::{BasePanel, Panel, PanelEvent},
        empty::{Empty, EmptyContent},
        form::{field, v_form},
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
        menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
        scroll::ScrollableElement as _,
    },
    div,
    prelude::{InteractiveElement as _, ParentElement as _, Styled as _},
    px, rems,
};

use super::{
    catalogue::{COMMANDS_PANEL_NAME, PROMPTS_PANEL_NAME},
    controls::{
        CONTROL_HEIGHT, button_row, confirm_card, empty_state, keep_control_keys, notice,
        text_button,
    },
    tool_panel::ToolPanel,
};
use crate::{
    client::Handle,
    snippets::{Snippet, SnippetKind, SnippetStore},
};

/// Fewest and most rows the text field shows before scrolling.
const TEXT_ROWS: (usize, usize) = (3, 8);
/// Short pause between bracketed-paste text and Enter so TUI agents (`claude`, `agy`, `opencode`)
/// finish handling the paste event before receiving the submit keypress.
pub(crate) const SUBMIT_DELAY: Duration = Duration::from_millis(50);

/// How a panel words what depends on the kind it lists.
struct Wording {
    /// The noun at the start of a label.
    noun: &'static str,
    /// The menu item that writes the text and presses Enter.
    run: &'static str,
    title_example: &'static str,
    text_hint: &'static str,
    empty: &'static str,
    no_target: &'static str,
}

fn wording(kind: SnippetKind) -> Wording {
    match kind {
        SnippetKind::Prompt => Wording {
            noun: "Prompt",
            run: "Send",
            title_example: "e.g. Commit and push",
            text_hint: "Prompt for the agent in the focused pane",
            empty: "Save prompts you reuse, and send or paste them into the focused pane.",
            no_target: "Focus a pane to send a prompt.",
        },
        SnippetKind::Command => Wording {
            noun: "Command",
            run: "Run",
            title_example: "e.g. Run the tests",
            text_hint: "Command for the shell in the focused pane",
            empty: "Save commands you reuse, and run or paste them into the focused pane.",
            no_target: "Focus a pane to run a command.",
        },
    }
}

struct SnippetForm {
    kind: SnippetKind,
    editing: Option<u64>,
    title: Entity<InputState>,
    text: Entity<TextareaState>,
    error: Option<SharedString>,
    /// Holds Tab inside the form so it cannot wander into the terminal.
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl SnippetForm {
    fn new(
        kind: SnippetKind,
        entry: Option<&Snippet>,
        window: &mut Window,
        cx: &mut Context<SnippetsPanel>,
    ) -> Self {
        let wording = wording(kind);
        let mut subscriptions = Vec::new();
        let initial_title = entry.map(|e| e.title.clone()).unwrap_or_default();
        let title = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(wording.title_example)
                .default_value(initial_title)
        });
        subscriptions.push(cx.subscribe_in(
            &title,
            window,
            |panel, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => panel.save_form(window, cx),
                InputEvent::Change => panel.clear_form_error(cx),
                InputEvent::Focus | InputEvent::Blur => {}
            },
        ));

        let initial_text = entry.map(|e| e.text.clone()).unwrap_or_default();
        let text = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx)
                .placeholder(wording.text_hint)
                .auto_grow(TEXT_ROWS.0, TEXT_ROWS.1);
            if !initial_text.is_empty() {
                state.set_value(initial_text, window, cx);
            }
            state
        });
        subscriptions.push(cx.subscribe_in(
            &text,
            window,
            |panel, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter {
                    secondary: true, ..
                } => panel.save_form(window, cx),
                InputEvent::Change => panel.clear_form_error(cx),
                InputEvent::PressEnter { .. } | InputEvent::Focus | InputEvent::Blur => {}
            },
        ));

        Self {
            kind,
            editing: entry.map(|e| e.id),
            title,
            text,
            error: None,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    fn render(&self, cx: &mut Context<SnippetsPanel>) -> AnyElement {
        let (heading, save_label) = if self.editing.is_some() {
            (format!("Edit {}", self.kind), "Save changes".to_owned())
        } else {
            let add = format!("Add {}", self.kind);
            (add.clone(), add)
        };
        let fields = v_form()
            .label_text_size(rems(0.75))
            .child(
                field().label("Title").child(
                    Input::new(&self.title)
                        .small()
                        .aria_label(format!("{} title", wording(self.kind).noun)),
                ),
            )
            .child(
                field()
                    .label(wording(self.kind).noun)
                    .child(Textarea::new(&self.text).small())
                    .description("Ctrl+Enter saves."),
            );

        div()
            .p(px(12.0))
            .rounded(cx.theme().radius)
            .bg(cx.theme().secondary)
            .border_1()
            .border_color(cx.theme().border)
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(div().text_sm().child(heading))
            .child(fields)
            .children(
                self.error
                    .clone()
                    .map(|error| Alert::error("snippets-form-error", error).small().text_xs()),
            )
            .child(
                button_row()
                    .child(
                        text_button("snippets-form-cancel", "Cancel").on_click(cx.listener(
                            |panel, _, window, cx| {
                                panel.close_form(window, cx);
                            },
                        )),
                    )
                    .child(
                        text_button("snippets-form-save", save_label)
                            .primary()
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.save_form(window, cx);
                            })),
                    ),
            )
            .focus_trap("snippets-form", &self.focus)
            .into_any_element()
    }
}

struct DeleteConfirm {
    id: u64,
    title: String,
    focus: FocusHandle,
}

pub struct SnippetsPanel {
    handle: Handle,
    store: SnippetStore,
    focus: FocusHandle,
    centre_focus: FocusHandle,
    form: Option<SnippetForm>,
    confirm: Option<DeleteConfirm>,
    error: Option<SharedString>,
}

impl SnippetsPanel {
    pub fn new(
        handle: Handle,
        store: SnippetStore,
        centre_focus: FocusHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            handle,
            store,
            focus: cx.focus_handle(),
            centre_focus,
            form: None,
            confirm: None,
            error: None,
        }
    }

    fn open_form(
        &mut self,
        entry: Option<&Snippet>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.confirm = None;
        let form = SnippetForm::new(self.store.kind(), entry, window, cx);
        form.title.update(cx, |title, cx| title.focus(window, cx));
        self.form = Some(form);
        cx.notify();
    }

    fn close_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.form = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn clear_form_error(&mut self, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.form
            && form.error.take().is_some()
        {
            cx.notify();
        }
    }

    fn save_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.form else {
            return;
        };
        let title = form.title.read(cx).value().to_string();
        let text = form.text.read(cx).value().to_string();
        let result = match form.editing {
            Some(id) => self.store.update(id, title, text).map(|_| ()),
            None => self.store.add(title, text).map(|_| ()),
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

    fn ask_delete(&mut self, id: u64, title: String, window: &mut Window, cx: &mut Context<Self>) {
        self.form = None;
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        self.confirm = Some(DeleteConfirm { id, title, focus });
        cx.notify();
    }

    fn close_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn confirm_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(confirm) = self.confirm.take() else {
            return;
        };
        match self.store.remove(confirm.id) {
            Ok(()) => self.error = None,
            Err(err) => self.error = Some(err.to_string().into()),
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Writes `text` into the focused pane and presses Enter.
    fn run(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(session) = self.handle.write_to_focused(text) {
            self.centre_focus.focus(window, cx);
            let handle = self.handle.clone();
            cx.spawn_in(window, async move |_, cx| {
                cx.background_executor().timer(SUBMIT_DELAY).await;
                handle.send_input(session, b"\r".to_vec());
            })
            .detach();
        }
        cx.notify();
    }

    /// Writes `text` into the focused pane and leaves it there to be edited or sent by hand.
    fn paste(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        // Without bracketed paste a line break at the end is an Enter, which would run it.
        if self
            .handle
            .write_to_focused(text.trim_end_matches('\n'))
            .is_some()
        {
            self.centre_focus.focus(window, cx);
        }
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(confirm) = &self.confirm {
            let on_background =
                self.focus.is_focused(window) || confirm.focus.is_focused(window);
            if event.keystroke.key == "escape" {
                self.close_confirm(window, cx);
                cx.stop_propagation();
                return;
            }
            if on_background {
                cx.stop_propagation();
                return;
            }
        }
        if let Some(form) = &self.form {
            let on_background = self.focus.is_focused(window) || form.focus.is_focused(window);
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

    fn render_confirm(&self, confirm: &DeleteConfirm, cx: &mut Context<Self>) -> AnyElement {
        let kind = self.store.kind();
        confirm_card(
            format!("Delete {kind}?"),
            format!(
                "Remove \"{}\" from your saved {}.",
                confirm.title,
                kind.plural()
            ),
            cx,
        )
        .m(px(0.0))
        .child(
            button_row()
                .child(
                    text_button("snippets-delete-cancel", "Cancel").on_click(cx.listener(
                        |panel, _, window, cx| {
                            panel.close_confirm(window, cx);
                        },
                    )),
                )
                .child(
                    text_button("snippets-delete-confirm", format!("Delete {kind}"))
                        .danger()
                        .on_click(cx.listener(|panel, _, window, cx| {
                            panel.confirm_delete(window, cx);
                        })),
                ),
        )
        .on_key_down(cx.listener(|panel, event: &KeyDownEvent, window, cx| {
            if event.keystroke.key == "escape" {
                panel.close_confirm(window, cx);
                cx.stop_propagation();
            }
        }))
        .focus_trap("snippets-delete-question", &confirm.focus)
        .into_any_element()
    }

    /// The button of a snippet. A click runs it, and a right click opens its actions.
    fn render_row(&self, entry: &Snippet, has_target: bool, cx: &mut Context<Self>) -> AnyElement {
        let id = entry.id;
        let panel = cx.weak_entity();
        let run = wording(self.store.kind()).run;
        let entry = Rc::new(entry.clone());
        let button = Button::new(("snippet", id))
            .xsmall()
            .h(px(CONTROL_HEIGHT))
            .px(px(8.0))
            .w_full()
            .min_w(px(0.0))
            .disabled(!has_target)
            .tooltip(entry.text.clone())
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .truncate()
                    .text_left()
                    .child(entry.title.clone()),
            )
            .on_click(cx.listener({
                let entry = Rc::clone(&entry);
                move |panel, _, window, cx| panel.run(&entry.text, window, cx)
            }));
        div()
            .id(("snippet-row", id))
            .flex_none()
            .child(button)
            .context_menu(move |menu, _, _| snippet_menu(menu, &panel, &entry, run, has_target))
            .into_any_element()
    }

    fn render_empty(&self, cx: &mut Context<Self>) -> Empty {
        let kind = self.store.kind();
        empty_state(format!("No {}", kind.plural()), wording(kind).empty).content(
            EmptyContent::new().child(
                Button::new("snippets-empty-add")
                    .label(format!("Add {kind}"))
                    .small()
                    .primary()
                    .on_click(cx.listener(|panel, _, window, cx| {
                        panel.open_form(None, window, cx);
                    })),
            ),
        )
    }
}

/// Fills the menu of a snippet. `run` names the action that also presses Enter.
fn snippet_menu(
    menu: PopupMenu,
    panel: &WeakEntity<SnippetsPanel>,
    entry: &Rc<Snippet>,
    run: &'static str,
    has_target: bool,
) -> PopupMenu {
    let item =
        |label: &'static str,
         act: fn(&mut SnippetsPanel, &Snippet, &mut Window, &mut Context<SnippetsPanel>)| {
            let (panel, entry) = (panel.clone(), Rc::clone(entry));
            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                _ = panel.update(cx, |panel, cx| act(panel, &entry, window, cx));
            })
        };
    menu.item(
        item(run, |panel, entry, window, cx| {
            panel.run(&entry.text, window, cx);
        })
        .disabled(!has_target),
    )
    .item(item("Copy", |_, entry, _, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(entry.text.clone()));
    }))
    .item(
        item("Paste", |panel, entry, window, cx| {
            panel.paste(&entry.text, window, cx);
        })
        .disabled(!has_target),
    )
    .separator()
    .item(item("Edit", |panel, entry, window, cx| {
        panel.open_form(Some(entry), window, cx);
    }))
    .item(
        item("Delete…", |panel, entry, window, cx| {
            panel.ask_delete(entry.id, entry.title.clone(), window, cx);
        })
        .danger(),
    )
}

impl ToolPanel for SnippetsPanel {
    fn set_handle(&mut self, handle: Handle) {
        self.handle = handle;
    }
}

impl BasePanel for SnippetsPanel {
    fn panel_name(&self) -> &'static str {
        match self.store.kind() {
            SnippetKind::Prompt => PROMPTS_PANEL_NAME,
            SnippetKind::Command => COMMANDS_PANEL_NAME,
        }
    }

    fn closable(&self, _: &App) -> bool {
        true
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for SnippetsPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        match self.store.kind() {
            SnippetKind::Prompt => "Prompts",
            SnippetKind::Command => "Commands",
        }
    }

    fn toolbar_buttons(
        &mut self,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Vec<Button>> {
        let add = Button::new("snippets-add")
            .icon(Icon::new(IconName::Plus))
            .xsmall()
            .ghost()
            .tooltip(format!("Add {}", self.store.kind()))
            .on_click(cx.listener(|panel, _, window, cx| panel.open_form(None, window, cx)));
        Some(vec![add])
    }
}

impl EventEmitter<PanelEvent> for SnippetsPanel {}

impl Focusable for SnippetsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for SnippetsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_target = self
            .handle
            .read(|m| m.focused.is_some_and(|id| m.panes.contains_key(&id)));
        let entries = self.store.entries();
        let warning = self.store.warning().map(|message| {
            Alert::warning("snippets-warning", message.to_owned())
                .small()
                .text_xs()
        });
        let error = self.error.clone().map(|message| {
            Alert::error("snippets-error", message)
                .small()
                .text_xs()
                .on_close(cx.listener(|panel, _, _, cx| {
                    panel.error = None;
                    cx.notify();
                }))
        });
        let form = self.form.as_ref().map(|form| form.render(cx));
        let confirm = self
            .confirm
            .as_ref()
            .map(|confirm| self.render_confirm(confirm, cx));
        let empty = (entries.is_empty() && form.is_none()).then(|| self.render_empty(cx));
        let no_target_hint = (!entries.is_empty() && !has_target)
            .then(|| notice(wording(self.store.kind()).no_target, cx).p(px(4.0)));
        let rows: Vec<AnyElement> = entries
            .iter()
            .map(|entry| self.render_row(entry, has_target, cx))
            .collect();

        div()
            .id(self.panel_name())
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
                    .gap(px(6.0))
                    .children(warning)
                    .children(error)
                    .children(form)
                    .children(confirm)
                    .children(no_target_hint)
                    .children(empty)
                    .children(rows)
                    .overflow_y_scrollbar(),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{
        ElementId, TestAppContext, VisualTestContext, px, size, test::TestWindowExt as _,
    };
    use trm_proto::{
        ClientMessage, Layout, PaneInfo, ProjectId, ProjectInfo, ServerMessage, SessionId, TabId,
        TabInfo,
    };

    use super::*;
    use crate::{
        client::TestDaemon,
        workbench::{
            controls::test_support::{assert_fit, click, is_shown, open_narrow},
            layout_math::{DEFAULT_RIGHT_DOCK_WIDTH, MIN_DOCK_EXTENT},
        },
    };

    fn attach_focused_pane(daemon: &TestDaemon, cx: &mut VisualTestContext) {
        daemon.answer(ServerMessage::Projects {
            projects: vec![ProjectInfo {
                id: ProjectId(1),
                name: "trm".into(),
                root: "/tmp/trm".into(),
            }],
        });
        daemon.answer(ServerMessage::Tabs {
            tabs: vec![TabInfo {
                id: TabId(1),
                project: ProjectId(1),
                title: "tab 1".into(),
                layout: Some(Layout::Pane(SessionId(1))),
            }],
        });
        daemon.answer(ServerMessage::Panes {
            panes: vec![PaneInfo {
                id: SessionId(1),
                tab: TabId(1),
                name: "claude".into(),
                running: true,
                pinned_cells: None,
            }],
        });
        daemon.answer(ServerMessage::Snapshot {
            session: SessionId(1),
            seq: 1,
            cols: 80,
            rows: 24,
            data: Vec::new(),
        });
        cx.run_until_parked();
        while daemon.next_request().is_some() {}
    }

    fn drain_pty_input(daemon: &TestDaemon) -> String {
        let mut out = Vec::new();
        while let Some(msg) = daemon.next_request() {
            if let ClientMessage::PtyInput {
                session: SessionId(1),
                data,
            } = msg
            {
                out.extend(data);
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// Opens the menu of the snippet and takes its item number `item`, counting from 1.
    fn choose(cx: &mut VisualTestContext, item: usize) {
        cx.update(|window, cx| {
            window.render_frame(cx);
            window.right_click(("snippet", 1u64), cx);
        });
        cx.run_until_parked();
        for _ in 0..item {
            cx.simulate_keystrokes("down");
        }
        cx.simulate_keystrokes("enter");
        cx.background_executor.advance_clock(SUBMIT_DELAY);
        cx.run_until_parked();
    }

    fn saved(text: &str) -> SnippetStore {
        SnippetStore::in_memory(
            SnippetKind::Command,
            vec![Snippet {
                id: 1,
                title: "Very long button title that must truncate cleanly".into(),
                text: text.into(),
            }],
        )
    }

    #[gpui_kit::test]
    fn every_control_fits_in_the_narrowest_dock(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let store = saved("Commit all staged changes and push to origin");
        let handle = daemon.handle();
        let (panel, cx) = open_narrow(&daemon, cx, move |_, cx| {
            SnippetsPanel::new(handle, store, cx.focus_handle(), cx)
        });
        attach_focused_pane(&daemon, cx);

        for width in [MIN_DOCK_EXTENT, DEFAULT_RIGHT_DOCK_WIDTH] {
            cx.simulate_resize(size(px(width), px(900.0)));
            cx.run_until_parked();
            if width == MIN_DOCK_EXTENT {
                assert_fit(cx, [ElementId::from(("snippet", 1u64))]);
            }
        }

        cx.simulate_resize(size(px(MIN_DOCK_EXTENT), px(900.0)));
        cx.run_until_parked();
        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.open_form(None, window, cx);
            });
        });
        cx.run_until_parked();
        assert_fit(
            cx,
            ["snippets-form-cancel".into(), "snippets-form-save".into()],
        );
    }

    #[gpui_kit::test]
    fn add_run_edit_and_delete(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let handle = daemon.handle();
        let (panel, cx) = open_narrow(&daemon, cx, move |_, cx| {
            SnippetsPanel::new(
                handle,
                SnippetStore::in_memory(SnippetKind::Prompt, Vec::new()),
                cx.focus_handle(),
                cx,
            )
        });
        attach_focused_pane(&daemon, cx);

        // Empty state opens the add form.
        click(cx, "snippets-empty-add");
        assert!(is_shown(cx, "snippets-form-save"));

        // Submitting empty shows an error and keeps the form open.
        click(cx, "snippets-form-save");
        assert!(is_shown(cx, "snippets-form-save"));
        cx.update(|_, cx| {
            let panel = panel.read(cx);
            assert_eq!(
                panel.form.as_ref().and_then(|f| f.error.as_deref()),
                Some("title is required")
            );
            assert!(panel.store.entries().is_empty());
        });

        // Fill title and prompt, then save.
        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                if let Some(form) = &panel.form {
                    form.title.update(cx, |state, cx| {
                        state.set_value("Commit & push".to_owned(), window, cx);
                    });
                    form.text.update(cx, |state, cx| {
                        state.set_value("Commitea y pushea los cambios".to_owned(), window, cx);
                    });
                }
            });
        });
        click(cx, "snippets-form-save");
        assert!(!is_shown(cx, "snippets-form-save"));
        assert!(is_shown(cx, ("snippet", 1u64)));

        // Clicking its button writes it to the focused pane and presses Enter.
        click(cx, ("snippet", 1u64));
        cx.background_executor.advance_clock(SUBMIT_DELAY);
        cx.run_until_parked();
        assert_eq!(drain_pty_input(&daemon), "Commitea y pushea los cambios\r");

        // Bracketed paste mode wraps the prompt text cleanly and sends Enter separately.
        daemon.print(SessionId(1), b"\x1b[?2004h");
        cx.run_until_parked();
        click(cx, ("snippet", 1u64));
        assert_eq!(
            drain_pty_input(&daemon),
            "\x1b[200~Commitea y pushea los cambios\x1b[201~"
        );
        cx.background_executor.advance_clock(SUBMIT_DELAY);
        cx.run_until_parked();
        assert_eq!(drain_pty_input(&daemon), "\r");

        // Edit the prompt and verify the updated text is sent with Enter.
        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                let entry = panel.store.entries()[0].clone();
                panel.open_form(Some(&entry), window, cx);
                if let Some(form) = &panel.form {
                    form.text.update(cx, |state, cx| {
                        state.set_value("Commit and push to main".to_owned(), window, cx);
                    });
                }
            });
        });
        click(cx, "snippets-form-save");
        click(cx, ("snippet", 1u64));
        cx.background_executor.advance_clock(SUBMIT_DELAY);
        cx.run_until_parked();
        assert_eq!(
            drain_pty_input(&daemon),
            "\x1b[200~Commit and push to main\x1b[201~\r"
        );

        // Delete confirmation cancels on Escape and deletes on confirm.
        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.ask_delete(1, "Commit & push".to_owned(), window, cx);
            });
        });
        cx.run_until_parked();
        assert!(is_shown(cx, "snippets-delete-confirm"));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!is_shown(cx, "snippets-delete-confirm"));
        assert!(is_shown(cx, ("snippet", 1u64)));

        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.ask_delete(1, "Commit & push".to_owned(), window, cx);
            });
        });
        cx.run_until_parked();
        click(cx, "snippets-delete-confirm");
        assert!(!is_shown(cx, ("snippet", 1u64)));
        assert!(is_shown(cx, "snippets-empty-add"));
    }

    #[gpui_kit::test]
    fn pasting_never_presses_enter(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let handle = daemon.handle();
        let (_, cx) = open_narrow(&daemon, cx, move |_, cx| {
            SnippetsPanel::new(handle, saved("cargo test\n"), cx.focus_handle(), cx)
        });
        attach_focused_pane(&daemon, cx);

        choose(cx, 3);
        assert_eq!(drain_pty_input(&daemon), "cargo test");
    }

    #[gpui_kit::test]
    fn without_a_pane_a_snippet_can_only_be_copied_or_managed(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let handle = daemon.handle();
        let (_, cx) = open_narrow(&daemon, cx, move |_, cx| {
            SnippetsPanel::new(handle, saved("cargo test"), cx.focus_handle(), cx)
        });

        // The actions that need a pane are disabled, so the first one that can be taken is Copy.
        choose(cx, 1);
        assert_eq!(
            cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text())),
            Some("cargo test".to_owned())
        );
        choose(cx, 3);
        assert!(is_shown(cx, "snippets-delete-confirm"));
    }

    #[gpui_kit::test]
    fn escape_closes_form_without_saving(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let handle = daemon.handle();
        let (_, cx) = open_narrow(&daemon, cx, move |_, cx| {
            SnippetsPanel::new(
                handle,
                SnippetStore::in_memory(SnippetKind::Prompt, Vec::new()),
                cx.focus_handle(),
                cx,
            )
        });
        click(cx, "snippets-empty-add");
        assert!(is_shown(cx, "snippets-form-save"));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!is_shown(cx, "snippets-form-save"));
        assert!(is_shown(cx, "snippets-empty-add"));
    }
}
