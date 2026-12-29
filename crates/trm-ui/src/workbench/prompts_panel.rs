//! Dockable Prompts panel: reusable prompt buttons that send into the focused pane.

use std::time::Duration;

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Div, Entity, EventEmitter, FocusHandle, Focusable,
    IntoElement, KeyDownEvent, Render, SharedString, Subscription, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, FocusTrapElement as _, Icon, Sizable as _,
        alert::Alert,
        button::{Button, ButtonVariants as _},
        dock::{BasePanel, Panel, PanelEvent},
        empty::{Empty, EmptyContent},
        form::{field, v_form},
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
        menu::{DropdownMenu as _, PopupMenuItem},
        scroll::ScrollableElement as _,
    },
    div,
    prelude::{InteractiveElement as _, ParentElement as _, Styled as _},
    px, rems,
};

use super::{
    catalogue::PROMPTS_PANEL_NAME,
    controls::{
        CONTROL_HEIGHT, button_row, confirm_card, empty_state, icon_button, keep_control_keys,
        notice, text_button,
    },
    tool_panel::ToolPanel,
};
use crate::{
    client::Handle,
    prompts::{PromptEntry, PromptStore},
};

/// Fewest and most rows the prompt textarea shows before scrolling.
const PROMPT_ROWS: (usize, usize) = (3, 8);
/// Short pause between bracketed-paste text and Enter so TUI agents (`claude`, `agy`, `opencode`)
/// finish handling the paste event before receiving the submit keypress.
pub(crate) const SUBMIT_DELAY: Duration = Duration::from_millis(50);

struct PromptForm {
    editing: Option<u64>,
    title: Entity<InputState>,
    prompt: Entity<TextareaState>,
    error: Option<SharedString>,
    /// Holds Tab inside the form so it cannot wander into the terminal.
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl PromptForm {
    fn new(
        entry: Option<&PromptEntry>,
        window: &mut Window,
        cx: &mut Context<PromptsPanel>,
    ) -> Self {
        let mut subscriptions = Vec::new();
        let initial_title = entry.map(|e| e.title.clone()).unwrap_or_default();
        let title = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("e.g. Commit and push")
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

        let initial_prompt = entry.map(|e| e.prompt.clone()).unwrap_or_default();
        let prompt = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx)
                .placeholder("Prompt to send to the focused pane (Ctrl+Enter saves)")
                .auto_grow(PROMPT_ROWS.0, PROMPT_ROWS.1);
            if !initial_prompt.is_empty() {
                state.set_value(initial_prompt, window, cx);
            }
            state
        });
        subscriptions.push(cx.subscribe_in(
            &prompt,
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
            editing: entry.map(|e| e.id),
            title,
            prompt,
            error: None,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    fn render(&self, cx: &mut Context<PromptsPanel>) -> AnyElement {
        let (heading, save_label) = if self.editing.is_some() {
            ("Edit prompt", "Save changes")
        } else {
            ("Add prompt", "Add prompt")
        };
        let fields = v_form()
            .label_text_size(rems(0.75))
            .child(
                field().label("Title").child(
                    Input::new(&self.title)
                        .small()
                        .aria_label("Prompt title"),
                ),
            )
            .child(
                field()
                    .label("Prompt")
                    .child(Textarea::new(&self.prompt).small())
                    .description("Sent to the focused pane when clicked. Ctrl+Enter saves."),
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
                    .map(|error| Alert::error("prompt-form-error", error).small().text_xs()),
            )
            .child(
                button_row()
                    .child(
                        text_button("prompts-form-cancel", "Cancel").on_click(cx.listener(
                            |panel, _, window, cx| {
                                panel.close_form(window, cx);
                            },
                        )),
                    )
                    .child(
                        text_button("prompts-form-save", save_label)
                            .primary()
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.save_form(window, cx);
                            })),
                    ),
            )
            .focus_trap("prompt-form", &self.focus)
            .into_any_element()
    }
}

struct DeleteConfirm {
    id: u64,
    title: String,
    focus: FocusHandle,
}

pub struct PromptsPanel {
    handle: Handle,
    store: PromptStore,
    focus: FocusHandle,
    centre_focus: FocusHandle,
    form: Option<PromptForm>,
    confirm: Option<DeleteConfirm>,
    error: Option<SharedString>,
}

impl PromptsPanel {
    pub fn new(
        handle: Handle,
        store: PromptStore,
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
        entry: Option<&PromptEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.confirm = None;
        let form = PromptForm::new(entry, window, cx);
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
        let prompt = form.prompt.read(cx).value().to_string();
        let result = match form.editing {
            Some(id) => self.store.update(id, title, prompt).map(|_| ()),
            None => self.store.add(title, prompt).map(|_| ()),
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

    fn trigger_prompt(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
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
        confirm_card(
            "Delete prompt?",
            format!("Remove \"{}\" from your saved prompts.", confirm.title),
            cx,
        )
        .m(px(0.0))
        .child(
            button_row()
                .child(
                    text_button("prompts-delete-cancel", "Cancel").on_click(cx.listener(
                        |panel, _, window, cx| {
                            panel.close_confirm(window, cx);
                        },
                    )),
                )
                .child(
                    text_button("prompts-delete-confirm", "Delete prompt")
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
        .focus_trap("prompt-delete-confirm", &confirm.focus)
        .into_any_element()
    }

    fn render_prompt_row(
        &self,
        entry: &PromptEntry,
        has_target: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = entry.id;
        let prompt_text = entry.prompt.clone();
        let tooltip: SharedString = if has_target {
            entry.prompt.clone().into()
        } else {
            "Focus a pane to send this prompt".into()
        };

        let run = Button::new(("prompt-run", id))
            .xsmall()
            .h(px(CONTROL_HEIGHT))
            .px(px(8.0))
            .flex_1()
            .flex_shrink(1.0)
            .min_w(px(0.0))
            .disabled(!has_target)
            .tooltip(tooltip)
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .truncate()
                    .text_left()
                    .child(entry.title.clone()),
            )
            .on_click(cx.listener(move |panel, _, window, cx| {
                panel.trigger_prompt(&prompt_text, window, cx);
            }));

        let panel_ref = cx.weak_entity();
        let edited = entry.clone();
        let delete_title = entry.title.clone();
        let menu = icon_button(("prompt-menu", id), IconName::Ellipsis, "Prompt actions")
            .dropdown_menu(move |menu, _, _| {
                let edit_panel = panel_ref.clone();
                let edit_entry = edited.clone();
                let delete_panel = panel_ref.clone();
                let delete_title = delete_title.clone();
                menu.item(PopupMenuItem::new("Edit").on_click(move |_, window, cx| {
                    _ = edit_panel.update(cx, |panel, cx| {
                        panel.open_form(Some(&edit_entry), window, cx);
                    });
                }))
                .item(
                    PopupMenuItem::new("Delete…")
                        .danger()
                        .on_click(move |_, window, cx| {
                            _ = delete_panel.update(cx, |panel, cx| {
                                panel.ask_delete(id, delete_title.clone(), window, cx);
                            });
                        }),
                )
            });

        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(run)
            .child(menu)
    }

    fn render_empty(cx: &mut Context<Self>) -> Empty {
        empty_state(
            "No prompts",
            "Save prompts you reuse and send them to the focused pane with one click.",
        )
        .content(
            EmptyContent::new().child(
                Button::new("prompts-empty-add")
                    .label("Add prompt")
                    .small()
                    .primary()
                    .on_click(cx.listener(|panel, _, window, cx| {
                        panel.open_form(None, window, cx);
                    })),
            ),
        )
    }
}

impl ToolPanel for PromptsPanel {
    fn set_handle(&mut self, handle: Handle) {
        self.handle = handle;
    }
}

impl BasePanel for PromptsPanel {
    fn panel_name(&self) -> &'static str {
        PROMPTS_PANEL_NAME
    }

    fn closable(&self, _: &App) -> bool {
        true
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for PromptsPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Prompts"
    }

    fn toolbar_buttons(
        &mut self,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Vec<Button>> {
        let add = Button::new("prompts-add")
            .icon(Icon::new(IconName::Plus))
            .xsmall()
            .ghost()
            .tooltip("Add prompt")
            .on_click(cx.listener(|panel, _, window, cx| panel.open_form(None, window, cx)));
        Some(vec![add])
    }
}

impl EventEmitter<PanelEvent> for PromptsPanel {}

impl Focusable for PromptsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for PromptsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_target = self
            .handle
            .read(|m| m.focused.is_some_and(|id| m.panes.contains_key(&id)));
        let entries = self.store.entries();
        let warning = self
            .store
            .warning()
            .map(|message| Alert::warning("prompts-warning", message.to_owned()).small().text_xs());
        let error = self.error.clone().map(|message| {
            Alert::error("prompts-error", message)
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
        let empty = (entries.is_empty() && form.is_none()).then(|| Self::render_empty(cx));
        let no_target_hint = (!entries.is_empty() && !has_target)
            .then(|| notice("Focus a pane to send a prompt.", cx).p(px(4.0)));
        let rows: Vec<Div> = entries
            .iter()
            .map(|entry| self.render_prompt_row(entry, has_target, cx))
            .collect();

        div()
            .id("prompts-panel")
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
    use gpui_kit::{ElementId, TestAppContext, VisualTestContext, px, size};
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

    #[gpui_kit::test]
    fn every_control_fits_in_the_narrowest_dock(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let store = PromptStore::in_memory(vec![PromptEntry {
            id: 1,
            title: "Very long prompt button title that must truncate cleanly".into(),
            prompt: "Commit all staged changes and push to origin".into(),
        }]);
        let handle = daemon.handle();
        let (panel, cx) = open_narrow(&daemon, cx, move |_, cx| {
            PromptsPanel::new(handle, store, cx.focus_handle(), cx)
        });
        attach_focused_pane(&daemon, cx);

        for width in [MIN_DOCK_EXTENT, DEFAULT_RIGHT_DOCK_WIDTH] {
            cx.simulate_resize(size(px(width), px(900.0)));
            cx.run_until_parked();
            if width == MIN_DOCK_EXTENT {
                assert_fit(
                    cx,
                    [
                        ElementId::from(("prompt-run", 1u64)),
                        ElementId::from(("prompt-menu", 1u64)),
                    ],
                );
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
            ["prompts-form-cancel".into(), "prompts-form-save".into()],
        );
    }

    #[gpui_kit::test]
    fn add_click_edit_and_delete_prompt(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let handle = daemon.handle();
        let (panel, cx) = open_narrow(&daemon, cx, move |_, cx| {
            PromptsPanel::new(
                handle,
                PromptStore::in_memory(Vec::new()),
                cx.focus_handle(),
                cx,
            )
        });
        attach_focused_pane(&daemon, cx);

        // Empty state opens the add form.
        click(cx, "prompts-empty-add");
        assert!(is_shown(cx, "prompts-form-save"));

        // Submitting empty shows an error and keeps the form open.
        click(cx, "prompts-form-save");
        assert!(is_shown(cx, "prompts-form-save"));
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
                    form.prompt.update(cx, |state, cx| {
                        state.set_value("Commitea y pushea los cambios".to_owned(), window, cx);
                    });
                }
            });
        });
        click(cx, "prompts-form-save");
        assert!(!is_shown(cx, "prompts-form-save"));
        assert!(is_shown(cx, ("prompt-run", 1u64)));

        // Clicking the prompt button writes it to the focused pane and presses Enter.
        click(cx, ("prompt-run", 1u64));
        cx.background_executor.advance_clock(SUBMIT_DELAY);
        cx.run_until_parked();
        assert_eq!(drain_pty_input(&daemon), "Commitea y pushea los cambios\r");

        // Bracketed paste mode wraps the prompt text cleanly and sends Enter separately.
        daemon.print(SessionId(1), b"\x1b[?2004h");
        cx.run_until_parked();
        click(cx, ("prompt-run", 1u64));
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
                    form.prompt.update(cx, |state, cx| {
                        state.set_value("Commit and push to main".to_owned(), window, cx);
                    });
                }
            });
        });
        click(cx, "prompts-form-save");
        click(cx, ("prompt-run", 1u64));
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
        assert!(is_shown(cx, "prompts-delete-confirm"));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!is_shown(cx, "prompts-delete-confirm"));
        assert!(is_shown(cx, ("prompt-run", 1u64)));

        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.ask_delete(1, "Commit & push".to_owned(), window, cx);
            });
        });
        cx.run_until_parked();
        click(cx, "prompts-delete-confirm");
        assert!(!is_shown(cx, ("prompt-run", 1u64)));
        assert!(is_shown(cx, "prompts-empty-add"));
    }

    #[gpui_kit::test]
    fn escape_closes_form_without_saving(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let handle = daemon.handle();
        let (_, cx) = open_narrow(&daemon, cx, move |_, cx| {
            PromptsPanel::new(
                handle,
                PromptStore::in_memory(Vec::new()),
                cx.focus_handle(),
                cx,
            )
        });
        click(cx, "prompts-empty-add");
        assert!(is_shown(cx, "prompts-form-save"));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!is_shown(cx, "prompts-form-save"));
        assert!(is_shown(cx, "prompts-empty-add"));
    }
}
