# GPUI UI/UX Craft Reference (`trm-ui`)

Reference patterns for **GPUI 0.3 + `gpui-kit` 1.0 (`gpui-component` + `assets`)** paired with [SKILL.md](../SKILL.md).

## 1. Semantic Theme Tokens (`cx.theme()`)

Read semantic tokens inside `render`, so theme changes reach every view:

```rust
use gpui_kit::component::ActiveTheme;

let theme = cx.theme();
div()
    .bg(theme.background)
    .text_color(theme.foreground)
    .border_1()
    .border_color(theme.border)
    .child(
        div()
            .text_color(theme.muted_foreground)
            .child("Idle"),
    )
```

What the tokens mean (`theme/theme_color.rs` in the kit source) and what `theme.rs` gives them:

| Token | Role |
| :--- | :--- |
| `background` / `foreground` | Panel surface / main text |
| `secondary` | Raised surface: cards, inline forms |
| `muted` / `muted_foreground` | Quiet surface / secondary text and placeholders |
| `border` | Hairline between surfaces; decorative, below 3:1 |
| `input` | Outline of fields and default buttons; must stay >= 3:1 |
| `accent` | **Hover background** of menu and list items and ghost buttons. Not the brand color |
| `primary` | The blue accent: checked controls, progress. The button fill is `button_primary` |
| `ring` | Focus ring |
| `link` | The accent as text |
| `success`, `warning`, `danger` | Status text and icons; as a fill, pair with their `_foreground` |

There is no `surface` or `focus` token.

For `trm-ui` specifically:
- **One source:** `crates/trm-ui/src/theme.rs` defines every color. `install` applies them right after `Theme::change(ThemeMode::Dark, None, cx)`; `main.rs` calls it once at startup.
- **VT terminal palette:** keep ANSI 16-color/VT colors isolated in `crates/trm-ui/src/palette.rs`, tuned to read cleanly against the terminal background.
- **No hex literals in panels.** Views import a `theme.rs` constant only for what has no kit token: git pills and worktrees, diff lines, model and effort badges, agent card tints. `BAR_COLOR`, `TEXT_MUTED` and the like stay public only because pills and cards mix them with those; anywhere else use the token.
- **Two reds:** `theme.danger` is error text; the fill of a destructive button is `button_danger`, which `.danger()` applies. Neither works as the other.

## 2. Icons (`IconName` & custom SVGs)

`gpui-kit` enables `assets`, which ships `IconName` (~101 baseline component icons) without bloating the binary with all ~1,800 upstream SVGs:

```rust
use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme, Icon};

Icon::new(IconName::Folder)
    .size(rems(0.9))
    .text_color(cx.theme().muted_foreground)
```

- **Custom SVGs:** keep brand/domain icons in a dedicated assets folder using `currentColor` for `fill`/`stroke`, and ingest them with `icon_named!` (or load dynamic SVG bytes via `Icon::data`).
- **Binary hygiene:** list the icons you use outside the default set in `ExtraIcons` (`crates/trm-ui/src/icons.rs`) instead of registering `AllAssets`. One that is in neither draws nothing.

## 3. Typography, Spacing & Depth (Dev Tool Aesthetic)

- **Spacing grid:** lock padding, gaps and heights to `4, 8, 12, 16, 24, 32` px (`px(4.0)`, `px(8.0)`, etc.).
- **Hierarchy:** separate panel titles, section labels and metadata using weight + contrast (`foreground` vs `muted_foreground`) instead of large size jumps. Group labels are `controls::section_heading`, in sentence case.
- **Monospace data:** use `Cascadia Mono` with tabular alignment for terminal output, timestamps, PIDs, ports, git SHAs and cron schedules.
- **Depth:** use 3–6% tonal surface shifts and `1px` hairline borders (`border_color(theme.border)`); avoid stacked heavy shadows or borders around every nested row.
- **Focus & active states:** visible focus ring in `theme.ring` (kit controls draw it themselves), never obscured by headers or scroll containers.

## 4. Responsive Layout in GPUI (`DockArea` & Container Width)

Desktop windows and docked panels are resized continuously. Do **not** assume a fixed width or web CSS media queries:

- **Workspace shell (`DockArea` + `DockSkin`):** let `gpui_kit::component::dock::DockArea` own splitters, drag/resize handles, collapsing edge docks, and persistent layout bounds (`crates/trm-ui/src/workbench/layout_math.rs`, `layout_persistence.rs`).
- **Container-width adaptation:** react to a panel's **own available width** (`container_query` / measured bounds), not only the outer window width, because a side dock can be narrow even on a 4K monitor.
  - Wide panel: icon + label + inline metadata/actions.
  - Medium panel: icon + truncated label; secondary metadata moves to subtitle or tooltip.
  - Narrow panel: compact icon-only controls (keeping `>= 24x24 px` hit target + accessible label/tooltip) or stacked vertical rows.
- **Flex overflow rule (critical):** every flexible row child holding text or paths must chain **`.flex_1().min_w(px(0.))`** before `.truncate()` / ellipsis; without `min_w(px(0.))`, long WSL paths or branch names push siblings off-screen.
- **Wrapping toolbars:** use `.flex_wrap()` on secondary filter/tag/button strips so controls wrap cleanly instead of clipping at narrow dock widths.
- **DPI & terminal grid:** use logical `px(...)` / `rems(...)` so GPUI scales across Windows DPI settings; preserve `MIN_COLS` / `MIN_ROWS` (`main.rs`) so the `alacritty_terminal` pane stays usable during aggressive resizing.

## 5. UX State Matrix (Workbench Panels)

| State | Rule |
| :--- | :--- |
| **Loading (<100 ms)** | Render directly; no spinner flash. |
| **Loading (0.1–1 s)** | Subtle inline indicator inside the active control; keep layout stable. |
| **Loading (>1 s)** | Layout-matched placeholder rows preserving scroll position. |
| **Empty** | Short title + 1-line explanation + **1 primary action** (e.g., "Add project", "Create cron job"). |
| **Error / Disconnected** | Plain-language cause + concrete recovery action (Retry / Reconnect); icon + text, never red border alone. |
| **Long / missing data** | Ellipsis/truncation for deep WSL paths and branch names; keep full path in tooltip or detail view. |

## 6. Building or Refactoring the `trm-ui` Theme

1. **Three layers:** raw palette values → semantic `Theme` roles (`background`, `secondary`, `foreground`, `muted_foreground`, `border`, `primary`, `ring`, `danger`) → optional component helpers. Panels read semantic roles only.
2. **One source of truth:** apply `trm` overrides only in `theme::install` (`crates/trm-ui/src/theme.rs`).
3. **Verify contrast in both modes** if light mode is added: `foreground` and `muted_foreground` on canvas/surface (>= 4.5:1), `ring` and `input` on every surface (>= 3:1), `link` and status colors as text (>= 4.5:1). The test in `theme.rs` checks them.
4. **Audit hardcoded colors:** grep `crates/trm-ui/src/` for `0x[0-9a-fA-F]{6}` and `rgb(`; map each to a semantic token or VT palette constant.

## 7. Testing and Looking

**Tests** use `#[gpui_kit::test]` (not `gpui::test`: `gpui` is not a direct dependency) in a `mod tests` inside `src/`.

- One panel: `workbench::controls::test_support` has `open_narrow` (the narrowest dock), `click`, `is_shown` and `assert_fit` (not cut, at least 24 px high). `client::TestDaemon` answers with `answer(ServerMessage)` and shows the requests with `next_request()`.
- Keyboard and whole window: `open_app` and `typed_into_shell` in the tests of `main.rs`. Copy `menus_and_the_closing_question_keep_their_keys`: type in the control, assert that no `PtyInput` was sent, close it, type again and assert that the text reaches the shell.
- Elements are found by the id given to the control, so give stable ids: `"panel-action"`, or `("panel-action", id)` for rows.
- After opening a panel the client may ask for lists again: assert on the request that matters, not that there are none.

**Rendering without touching the user's session:**

1. Start a private daemon: `trm-daemon serve --socket <tmp>/daemon.sock` (redirect its output, or the shell hangs).
2. Copy the executable to a Windows temp folder under another name. If `trm-ui.exe` is locked, the fresh build is the newest `C:\cargo-target\trm\debug\build\trm-ui\*\out\trm_ui.exe`.
3. Run it with `APPDATA` pointing to a temp folder whose `trm\daemons.json` names that socket, and with `TRM_WSL_DAEMON` and `TRM_WSL_SOCKET` unset. Shortcuts (`trm\keybindings.conf`) are read from there too; the panel layout is stored by the daemon, so the private one keeps its own.
4. Capture with `PrintWindow`, click with `PostMessage`. Stop only the processes you started, by PID or by that socket path, and delete the temp folders.

## 8. Accessibility Numbers (WCAG 2.2 AA)

- Contrast: **>= 4.5:1** for normal text; **>= 3:1** for large text, icons and interactive control borders.
- Pointer targets: at least **24x24 px** for icon buttons/controls.
- Keyboard-first: every panel action reachable by keyboard with logical focus order and visible focus state.
- Never convey agent status, git state or errors by color alone (always pair with an `IconName` icon and/or concise text label).

## 9. Shared Controls and Panel Template

`crates/trm-ui/src/workbench/controls.rs`; extend it only when two panels need the same thing.

| Need | Helper |
| :--- | :--- |
| Root of a docked panel (focus, background, keys) | `panel_root(id, &focus, cx)` |
| Button with label, with icon only | `text_button(id, label)`, `icon_button(id, icon, tooltip)`; then `.primary()`, `.danger()`, `.ghost()` |
| Clickable list row | `row_button(id)`, with its content in one full-width child |
| Expandable row | `disclosure_icon(expanded)` |
| Group label, quiet line, empty panel | `section_heading`, `notice`, `empty_state` |
| Header of a file or diff | `viewer_header(title, close, cx)` |
| Question before a destructive action | `confirm_card(title, consequences, cx)` + `button_row()` |
| Daemon or agent state | `connection_status`, `agent_status_icon` |
| Keys, when the root is not `panel_root` | `keep_control_keys(&focus, window, cx)` at the end of `on_key_down` |

A form with several fields goes in a `FloatingPanel` (`cron_form.rs`, `worktree_form.rs`): it lives outside `TerminalView`, so its keys cannot leak, and the content closes it with `window.close_dialog(cx)`.

A docked panel also implements `ToolPanel` (`tool_panel.rs`), joins the list in `create_workbench` and has an entry in `PANEL_CATALOGUE`.

Template with an inline question (compiled and tested against the current code):

```rust
use gpui_kit::{
    Context, FocusHandle, IntoElement, KeyDownEvent, Render, Window,
    assets::IconName,
    component::{FocusTrapElement as _, button::ButtonVariants as _},
    prelude::{InteractiveElement as _, ParentElement as _},
};

use super::controls::{
    button_row, confirm_card, icon_button, panel_root, section_heading, text_button,
};

struct ExamplePanel {
    focus: FocusHandle,
    question_focus: FocusHandle,
    asking: bool,
}

impl ExamplePanel {
    fn ask(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.asking = true;
        self.question_focus.focus(window, cx);
        cx.notify();
    }

    fn close_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.asking = false;
        self.focus.focus(window, cx);
        cx.notify();
    }
}

impl Render for ExamplePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let question = self.asking.then(|| {
            confirm_card("Delete the job?", "This cannot be undone.", cx)
                .child(
                    button_row()
                        .child(text_button("example-cancel", "Cancel").on_click(
                            cx.listener(|this, _, window, cx| this.close_question(window, cx)),
                        ))
                        .child(text_button("example-delete", "Delete job").danger().on_click(
                            cx.listener(|this, _, window, cx| {
                                // self.handle.<the request>
                                this.close_question(window, cx);
                            }),
                        )),
                )
                // On the question, not on the root: the root's listener would run first.
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        this.close_question(window, cx);
                        cx.stop_propagation();
                    }
                }))
                .focus_trap("example-question", &self.question_focus)
        });
        panel_root("example-panel", &self.focus, cx)
            .child(section_heading("Jobs", cx))
            .child(
                icon_button("example-ask", IconName::Close, "Delete job…")
                    .on_click(cx.listener(|this, _, window, cx| this.ask(window, cx))),
            )
            .children(question)
    }
}
```

```rust
#[gpui_kit::test]
fn the_question_closes_with_escape(cx: &mut TestAppContext) {
    let daemon = TestDaemon::new();
    let (_, cx) = open_narrow(&daemon, cx, |_, cx| ExamplePanel {
        focus: cx.focus_handle(),
        question_focus: cx.focus_handle(),
        asking: false,
    });
    click(cx, "example-ask");
    assert_fit(cx, ["example-cancel".into(), "example-delete".into()]);
    cx.simulate_keystrokes("escape");
    assert!(!is_shown(cx, "example-delete"));
}
```

## 10. Kit Behaviors That Bite

- **Focus:** `Button` and `Checkbox` do not take the focus when clicked, so the terminal keeps it. Closing a form, question or inline field must give it back explicitly: to the panel, or to the centre if it came from the terminal.
- **Escape order:** key bindings of kit controls run first, then `on_key_down` listeners from the child up; on one element, the first registered. `panel_root` already registers one, so handle Escape on a child (template above), or write a single `on_key_down` that checks Escape and ends with `keep_control_keys` (`projects_panel.rs`).
- **Shortcuts:** `intercept_keystrokes` in `main.rs` sees keys before any view. Shortcuts, Tab and arrows are taken only while the terminal has the focus; the palette and the closing question have their own guards there. A new overlay over the window needs one too.
- **`AlertDialog`:** Enter confirms even with Cancel focused. Only for questions where that is harmless.
- **`DropdownMenu`:** its content is built once per open. For data that arrives later, request it in `on_open_change` and call `menu.rebuild` from `cx.observe_in` (worktree picker in `centre.rs`).
- **`Command`:** give every item a `label`, which is what the search matches; `child` only changes how it looks. `on_confirm` gives the index in the full list.
- **`TabBar`:** `last_empty_space` is drawn only if the bar has a suffix or a menu. Buttons inside a `Tab` need `cx.stop_propagation()`, or the click also selects the tab.
- **`ButtonCustomVariant`:** `.color()` is painted at 20% opacity at rest. For an exact fill also set `.bg(rgb(CONSTANT))`.
- **Controls inside a terminal pane:** stop the mouse-down on their container, or the press starts a text selection.
- **Pane header height** (`PANE_HEADER_HEIGHT`) is part of the grid geometry: controls there must fit in it, not grow it.
