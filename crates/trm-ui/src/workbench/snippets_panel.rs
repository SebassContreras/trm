//! Dockable Prompts and Commands panels: reusable texts, one click away.
//!
//! A prompt goes to the agent in the focused pane. A command needs no pane: it runs in the
//! background, or is pasted in a shell of its own.

use std::{collections::HashMap, rc::Rc, time::Duration};

use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Div, Entity, EventEmitter,
    FocusHandle, Focusable, IntoElement, KeyDownEvent, Render, SharedString, Subscription, Task,
    WeakEntity, Window,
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
        spinner::Spinner,
    },
    div,
    prelude::{
        InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _, Styled as _,
    },
    px, rems,
};
use trm_proto::CommandRunId;

use super::{
    catalogue::{COMMANDS_PANEL_NAME, PROMPTS_PANEL_NAME},
    controls::{
        CONTROL_HEIGHT, button_row, code_block, confirm_card, empty_state, icon_button,
        keep_control_keys, notice, text_button,
    },
    tool_panel::ToolPanel,
};
use crate::{
    client::{Handle, Model},
    command_runs::CommandRun,
    snippets::{Snippet, SnippetKind, SnippetStore},
};

/// Fewest and most rows the text field shows before scrolling.
const TEXT_ROWS: (usize, usize) = (3, 8);
/// Short pause between bracketed-paste text and Enter so TUI agents (`claude`, `agy`, `opencode`)
/// finish handling the paste event before receiving the submit keypress.
pub(crate) const SUBMIT_DELAY: Duration = Duration::from_millis(50);
/// How long a new shell may take to say that its prompt is ready before a command is pasted
/// anyway: `sh` never says it.
const PROMPT_LIMIT: Duration = Duration::from_secs(5);
/// How long the mark of a command that ended well stays. A failure stays until the next run.
const SUCCESS_SHOWN: Duration = Duration::from_secs(5);
/// Most height the output of a command takes before scrolling.
const OUTPUT_HEIGHT: f32 = 240.0;

/// How a panel words what depends on the kind it lists.
struct Wording {
    /// The noun at the start of a label.
    noun: &'static str,
    /// The menu item for what a click does.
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
            text_hint: "Shell command, run in the folder of the project",
            empty: "Save commands you reuse, and run them in the background or paste them in a new shell.",
            no_target: "Open a project to run a command.",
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
    /// The timers that take away the marks of the commands that ended well.
    expiring: HashMap<u64, Task<()>>,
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
            expiring: HashMap::new(),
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

    /// Whether there is somewhere to send a prompt, or to run a command.
    fn has_target(&self) -> bool {
        let kind = self.store.kind();
        self.handle.read(|m: &Model| match kind {
            SnippetKind::Prompt => m.focused.is_some_and(|id| m.panes.contains_key(&id)),
            SnippetKind::Command => m.active_project().is_some(),
        })
    }

    /// The last run of a command. Prompts have none, and share their ids with the commands.
    fn last_run(&self, id: u64) -> Option<CommandRun> {
        match self.store.kind() {
            SnippetKind::Prompt => None,
            SnippetKind::Command => self
                .handle
                .read(|m| m.command_runs.get(CommandRunId(id)).cloned()),
        }
    }

    /// Starts the time of each mark of success in sight. Opening its output or running the command
    /// again stops it.
    fn expire_successes(&mut self, cx: &mut Context<Self>) {
        if self.store.kind() == SnippetKind::Prompt {
            return;
        }
        for id in self.store.entries().iter().map(|entry| entry.id) {
            let run = CommandRunId(id);
            if !self.handle.read(|m| m.command_runs.is_settled(run)) {
                self.expiring.remove(&id);
                continue;
            }
            self.expiring.entry(id).or_insert_with(|| {
                cx.spawn(async move |panel, cx| {
                    cx.background_executor().timer(SUCCESS_SHOWN).await;
                    _ = panel.update(cx, |panel, cx| {
                        panel.handle.forget_command_run(run);
                        cx.notify();
                    });
                })
            });
        }
    }

    /// Runs a command in the background, or sends a prompt: writes it into the focused pane and
    /// presses Enter.
    fn run(&mut self, entry: &Snippet, window: &mut Window, cx: &mut Context<Self>) {
        if self.store.kind() == SnippetKind::Command {
            self.expiring.remove(&entry.id);
            self.handle.run_command(CommandRunId(entry.id), &entry.text);
        } else if let Some(session) = self.handle.write_to_focused(&entry.text) {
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

    /// Writes the text into the focused pane, or a command into a new shell, and leaves it there
    /// to be edited or sent by hand.
    fn paste(&mut self, entry: &Snippet, window: &mut Window, cx: &mut Context<Self>) {
        // Without bracketed paste a line break at the end is an Enter, which would run it.
        let text = entry.text.trim_end_matches('\n');
        if self.store.kind() == SnippetKind::Command {
            self.handle.paste_in_new_shell(text);
            self.centre_focus.focus(window, cx);
            let handle = self.handle.clone();
            cx.spawn(async move |_, cx| {
                cx.background_executor().timer(PROMPT_LIMIT).await;
                handle.paste_without_prompt();
            })
            .detach();
        } else if self.handle.write_to_focused(text).is_some() {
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

    /// What a command that ended left: its result, and its output if it is open.
    fn render_result(
        &self,
        id: u64,
        exit_code: Option<i32>,
        output: &str,
        shown: bool,
        cx: &mut Context<Self>,
    ) -> (Button, Option<Div>) {
        let theme = cx.theme();
        let (icon, color, result) = match exit_code {
            Some(0) => (IconName::CircleCheck, theme.success, "Finished".to_owned()),
            Some(code) => (
                IconName::CircleX,
                theme.danger,
                format!("Failed with code {code}"),
            ),
            None => (IconName::CircleX, theme.danger, "Did not finish".to_owned()),
        };
        let action = if shown { "Hide" } else { "Show" };
        let toggle = icon_button(
            ("snippet-result", id),
            icon,
            format!("{result}. {action} its output"),
        )
        .icon(Icon::new(icon).text_color(color))
        .on_click(cx.listener(move |panel, _, _, cx| {
            panel.expiring.remove(&id);
            panel.handle.toggle_command_output(CommandRunId(id));
            cx.notify();
        }));
        let output = match output.trim_end() {
            "" => "(no output)".to_owned(),
            text => text.to_owned(),
        };
        let details = shown.then(|| {
            div()
                .p(px(8.0))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .rounded(theme.radius)
                .bg(theme.secondary)
                .text_xs()
                .child(result)
                .child(
                    div()
                        .id(("snippet-output", id))
                        .debug_selector(|| "snippet-output".to_owned())
                        .max_h(px(OUTPUT_HEIGHT))
                        .overflow_y_scroll()
                        .child(code_block(output, cx)),
                )
        });
        (toggle, details)
    }

    /// The button of a snippet. A click runs it, and a right click opens its actions.
    fn render_row(&self, entry: &Snippet, has_target: bool, cx: &mut Context<Self>) -> AnyElement {
        let id = entry.id;
        let panel = cx.weak_entity();
        let wording = wording(self.store.kind());
        let last_run = self.last_run(id);
        let running = matches!(last_run, Some(CommandRun::Running { .. }));
        let (result, details) = match &last_run {
            Some(CommandRun::Finished {
                exit_code,
                output,
                shown,
            }) => {
                let (toggle, details) = self.render_result(id, *exit_code, output, *shown, cx);
                (Some(toggle), details)
            }
            Some(CommandRun::Running { .. }) | None => (None, None),
        };
        let entry = Rc::new(entry.clone());
        let button = Button::new(("snippet", id))
            .xsmall()
            .h(px(CONTROL_HEIGHT))
            .px(px(8.0))
            .flex_1()
            .flex_shrink(1.0)
            .min_w(px(0.0))
            .disabled(!has_target || running)
            .tooltip(if running {
                format!("Running: {}", entry.text)
            } else {
                entry.text.clone()
            })
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_left()
                            .child(entry.title.clone()),
                    )
                    .children(running.then(|| Spinner::new().xsmall())),
            )
            .on_click(cx.listener({
                let entry = Rc::clone(&entry);
                move |panel, _, window, cx| panel.run(&entry, window, cx)
            }));
        div()
            .id(("snippet-row", id))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(button)
                    .children(result),
            )
            .children(details)
            .context_menu(move |menu, _, _| {
                snippet_menu(menu, &panel, &entry, &wording, has_target, running)
            })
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

/// Fills the menu of a snippet. A command that is `running` can be stopped but not deleted, or
/// nothing would be left to stop it with.
fn snippet_menu(
    menu: PopupMenu,
    panel: &WeakEntity<SnippetsPanel>,
    entry: &Rc<Snippet>,
    wording: &Wording,
    has_target: bool,
    running: bool,
) -> PopupMenu {
    let item =
        |label: &'static str,
         act: fn(&mut SnippetsPanel, &Snippet, &mut Window, &mut Context<SnippetsPanel>)| {
            let (panel, entry) = (panel.clone(), Rc::clone(entry));
            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                _ = panel.update(cx, |panel, cx| act(panel, &entry, window, cx));
            })
        };
    menu.item(if running {
        item("Stop", |panel, entry, _, cx| {
            panel.handle.stop_command(CommandRunId(entry.id));
            cx.notify();
        })
    } else {
        item(wording.run, SnippetsPanel::run).disabled(!has_target)
    })
    .item(item("Copy", |_, entry, _, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(entry.text.clone()));
    }))
    .item(item("Paste", SnippetsPanel::paste).disabled(!has_target))
    .separator()
    .item(item("Edit", |panel, entry, window, cx| {
        panel.open_form(Some(entry), window, cx);
    }))
    .item(
        item("Delete…", |panel, entry, window, cx| {
            panel.ask_delete(entry.id, entry.title.clone(), window, cx);
        })
        .danger()
        .disabled(running),
    )
}

impl ToolPanel for SnippetsPanel {
    fn set_handle(&mut self, handle: Handle) {
        self.handle = handle;
        self.expiring.clear();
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
        self.expire_successes(cx);
        let has_target = self.has_target();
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

    fn saved(kind: SnippetKind, text: &str) -> SnippetStore {
        SnippetStore::in_memory(
            kind,
            vec![Snippet {
                id: 1,
                title: "Very long button title that must truncate cleanly".into(),
                text: text.into(),
            }],
        )
    }

    /// Ends the command as the daemon would.
    fn finish(
        daemon: &TestDaemon,
        cx: &mut VisualTestContext,
        exit_code: Option<i32>,
        output: &str,
    ) {
        daemon.answer(ServerMessage::CommandFinished {
            run: CommandRunId(1),
            exit_code,
            output: output.into(),
        });
        cx.run_until_parked();
    }

    fn has_output(cx: &mut VisualTestContext) -> bool {
        cx.update(|window, cx| window.render_frame(cx));
        cx.debug_bounds("snippet-output").is_some()
    }

    /// The panel with one command, and a pane in which something else may be running.
    fn open_commands<'a>(
        daemon: &TestDaemon,
        cx: &'a mut TestAppContext,
        text: &str,
    ) -> &'a mut VisualTestContext {
        let handle = daemon.handle();
        let store = saved(SnippetKind::Command, text);
        let (_, cx) = open_narrow(daemon, cx, move |_, cx| {
            SnippetsPanel::new(handle, store, cx.focus_handle(), cx)
        });
        attach_focused_pane(daemon, cx);
        cx
    }

    #[gpui_kit::test]
    fn a_command_runs_in_the_background_and_shows_only_its_failure(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let cx = open_commands(&daemon, cx, "cargo test");
        let run = ClientMessage::RunCommand {
            run: CommandRunId(1),
            project: ProjectId(1),
            cwd: None,
            command: "cargo test".into(),
        };

        // Nothing is typed in the pane, and one that is running is not started twice.
        click(cx, ("snippet", 1u64));
        cx.background_executor.advance_clock(SUBMIT_DELAY);
        cx.run_until_parked();
        assert_eq!(daemon.next_request().as_ref(), Some(&run));
        click(cx, ("snippet", 1u64));
        assert_eq!(daemon.next_request(), None);
        assert!(!is_shown(cx, ("snippet-result", 1u64)));

        finish(&daemon, cx, Some(0), "42 passed");
        assert!(!has_output(cx));
        click(cx, ("snippet-result", 1u64));
        assert!(has_output(cx));

        click(cx, ("snippet", 1u64));
        assert_eq!(daemon.next_request().as_ref(), Some(&run));
        assert!(!has_output(cx));
        finish(&daemon, cx, Some(101), "1 failed");
        assert!(has_output(cx));
        click(cx, ("snippet-result", 1u64));
        assert!(!has_output(cx));
    }

    /// Lets `time` pass with the panel in sight.
    fn wait(cx: &mut VisualTestContext, time: Duration) {
        cx.update(|window, cx| window.render_frame(cx));
        cx.background_executor.advance_clock(time);
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn the_mark_of_a_success_goes_away_by_itself(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let cx = open_commands(&daemon, cx, "cargo test");
        let result = ("snippet-result", 1u64);
        let almost = SUCCESS_SHOWN - Duration::from_secs(1);

        click(cx, ("snippet", 1u64));
        finish(&daemon, cx, Some(0), "42 passed");
        wait(cx, almost);
        assert!(is_shown(cx, result));
        wait(cx, Duration::from_secs(1));
        assert!(!is_shown(cx, result));

        // The time of a run does not count for the next one.
        click(cx, ("snippet", 1u64));
        finish(&daemon, cx, Some(0), "42 passed");
        wait(cx, almost);
        click(cx, ("snippet", 1u64));
        finish(&daemon, cx, Some(0), "42 passed");
        wait(cx, almost);
        assert!(is_shown(cx, result));

        // Its output stays while it is open.
        click(cx, result);
        wait(cx, SUCCESS_SHOWN * 2);
        assert!(has_output(cx));
        click(cx, result);
        wait(cx, SUCCESS_SHOWN);
        assert!(!is_shown(cx, result));

        // A failure waits for the user, also with its output closed.
        click(cx, ("snippet", 1u64));
        finish(&daemon, cx, Some(101), "1 failed");
        click(cx, result);
        wait(cx, SUCCESS_SHOWN * 2);
        assert!(is_shown(cx, result));
    }

    #[gpui_kit::test]
    fn a_running_command_is_stopped_from_its_menu(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let cx = open_commands(&daemon, cx, "sleep 300");
        click(cx, ("snippet", 1u64));
        while daemon.next_request().is_some() {}

        choose(cx, 1);
        assert_eq!(
            daemon.next_request(),
            Some(ClientMessage::KillCommand {
                run: CommandRunId(1)
            })
        );
        finish(&daemon, cx, None, "killed by the user");
        assert!(!is_shown(cx, ("snippet-result", 1u64)));
        // The first action is the one that runs it again.
        choose(cx, 1);
        assert!(matches!(
            daemon.next_request(),
            Some(ClientMessage::RunCommand { .. })
        ));
    }

    /// The shell that was asked for, as the daemon announces it.
    fn open_shell(daemon: &TestDaemon, cx: &mut VisualTestContext) {
        assert!(matches!(
            daemon.next_request(),
            Some(ClientMessage::CreatePane { command: None, .. })
        ));
        let pane = |id| Layout::Pane(SessionId(id));
        daemon.answer(ServerMessage::PaneCreated {
            pane: PaneInfo {
                id: SessionId(2),
                tab: TabId(1),
                name: "pane-2".into(),
                running: true,
                pinned_cells: None,
            },
            tab: TabInfo {
                id: TabId(1),
                project: ProjectId(1),
                title: "tab 1".into(),
                layout: Some(Layout::Split {
                    axis: trm_proto::SplitAxis::Horizontal,
                    ratio: 500,
                    first: Box::new(pane(1)),
                    second: Box::new(pane(2)),
                }),
            },
        });
        cx.run_until_parked();
    }

    fn typed(data: &[u8]) -> Option<ClientMessage> {
        Some(ClientMessage::PtyInput {
            session: SessionId(2),
            data: data.to_vec(),
        })
    }

    #[gpui_kit::test]
    fn a_pasted_command_waits_for_the_prompt_of_its_own_shell(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let cx = open_commands(&daemon, cx, "cd /tmp\nls\n");
        choose(cx, 3);
        open_shell(&daemon, cx);

        // Before the prompt, a line break would run the first line.
        daemon.print(SessionId(2), b"Welcome\r\n");
        assert_eq!(daemon.next_request(), None);
        daemon.print(SessionId(2), b"\x1b[?2004h$ ");
        assert_eq!(
            daemon.next_request(),
            typed(b"\x1b[200~cd /tmp\rls\x1b[201~")
        );

        // It is pasted once.
        daemon.print(SessionId(2), b"\x1b[?2004h$ ");
        cx.background_executor.advance_clock(PROMPT_LIMIT);
        cx.run_until_parked();
        assert_eq!(daemon.next_request(), None);
    }

    #[gpui_kit::test]
    fn a_shell_that_never_announces_its_prompt_gets_the_command_too(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let cx = open_commands(&daemon, cx, "ls\n");
        choose(cx, 3);
        open_shell(&daemon, cx);
        daemon.print(SessionId(2), b"$ ");
        assert_eq!(daemon.next_request(), None);
        cx.background_executor.advance_clock(PROMPT_LIMIT);
        cx.run_until_parked();
        assert_eq!(daemon.next_request(), typed(b"ls"));
    }

    #[gpui_kit::test]
    fn the_command_of_a_shell_that_did_not_open_goes_nowhere_else(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let cx = open_commands(&daemon, cx, "ls");
        choose(cx, 3);
        daemon.answer(ServerMessage::Error(
            trm_proto::ProtocolError::SessionStartFailed {
                reason: "no more terminals".into(),
            },
        ));
        open_shell(&daemon, cx);
        daemon.print(SessionId(2), b"\x1b[?2004h$ ");
        assert_eq!(daemon.next_request(), None);
    }

    #[gpui_kit::test]
    fn every_control_fits_in_the_narrowest_dock(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let store = saved(SnippetKind::Command, "cargo test --workspace");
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
                click(cx, ("snippet", 1u64));
                finish(
                    &daemon,
                    cx,
                    Some(1),
                    "a line of output much longer than the dock",
                );
                assert_fit(
                    cx,
                    [
                        ElementId::from(("snippet", 1u64)),
                        ElementId::from(("snippet-result", 1u64)),
                    ],
                );
                let output = cx.debug_bounds("snippet-output");
                assert!(output.is_some_and(|b| b.right() <= px(MIN_DOCK_EXTENT)));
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
            SnippetsPanel::new(
                handle,
                saved(SnippetKind::Prompt, "cargo test\n"),
                cx.focus_handle(),
                cx,
            )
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
            SnippetsPanel::new(
                handle,
                saved(SnippetKind::Prompt, "cargo test"),
                cx.focus_handle(),
                cx,
            )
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
