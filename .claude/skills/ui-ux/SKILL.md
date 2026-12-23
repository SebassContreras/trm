---
name: ui-ux
description: Designs, builds and reworks trm-ui desktop interfaces on GPUI 0.3 and gpui-kit 1.0 (gpui-component + assets), covering semantic Theme tokens via cx.theme(), light/dark themes, IconName and custom SVG icons (icon_named!), responsive DockArea/container-width layouts, workbench panels, states, contrast and accessibility, plus gpui_kit::test checks. Use when asked to "improve the UI/UX", "unify the color palette", "add icons", "make it responsive on resize", "redesign a workbench panel" or "audit the visual design". Do not use for non-visual Rust refactoring (use refactor), diffs or PR reviews (use review), or daemon/PTY E2E tests (delegate to qa-engineer).
---

# UI/UX (trm-ui / GPUI 0.3 + gpui-kit 1.0)

Produces deliberate, cohesive, high-performance desktop UI inside `trm-ui` using **native GPUI + `gpui-kit` primitives, semantic `Theme` tokens, and `IconName` assets**—never scattered hardcoded `u32` hex constants or web CSS habits.

## Structure & GPUI rules

- **Stack:** `gpui-kit = "=1.0.0"` (`gpui-pre`, `component`, `assets` — pinned as one unit), `gpui 0.3`, `gpui-component 1.0`, `alacritty_terminal 0.26`. Font baseline: `Cascadia Mono` (`FONT_FAMILY` in `crates/trm-ui/src/main.rs`).
- **Responsive layout (desktop / dock resizing):** GPUI has no CSS media queries. Use **`DockArea` / `DockSkin`** splitters and collapsing edge docks (`trm-ui/src/workbench/`), **container-width conditions / `container_query`** (adapt to the panel's own width, not only outer window width), and flex constraints (`.flex_1().min_w(px(0.)).truncate()`, `flex_wrap()`, bounded `min_w`/`max_w`). Follow section 4 of [references/craft-reference.md](references/craft-reference.md).
- **Frame budget:** GPUI renders like a game engine (~8.33 ms / 120 FPS). Keep `Render::render` fast and allocation-light; call `cx.notify()` only on entities (`Entity<T>`) whose state changed.
- **Container vs. presenter:** workbench panels (`crates/trm-ui/src/workbench/*.rs`) coordinate `Entity<T>` state and actions; reusable visual pieces are stateless `IntoElement` builders. `workbench/controls.rs` holds the ones every panel shares (`text_button`, `icon_button`, `row_button`, `panel_root`, `section_heading`, `viewer_header`, `confirm_card`, `empty_state`, `notice`): use them before calling `Button` directly, so heights and keyboard behavior stay the same.
- **Kit first:** before building a control with `div()`, check whether the kit has it (table below) and read its API in the kit source, not from memory: `/mnt/c/Users/*/.cargo/registry/src/*/gpui-component-1.0.0/src`. A `div()` stays only for layout, or when the kit component does not fit; then say why.
- **Tokens only (`cx.theme()`):** read semantic `Hsla` colors from `cx.theme()`. `crates/trm-ui/src/theme.rs` is the only file that defines colors: `install` writes the palette into the kit theme, and colors without a kit token (git, diff, agent modes) are named constants there. Token meanings are in section 1 of [references/craft-reference.md](references/craft-reference.md); in short, `accent` is a **hover background**, not the brand color: use `ring` for focus and `primary` for the main action. `surface` and `focus` do not exist. `crates/trm-ui/src/palette.rs` stays dedicated to VT terminal ANSI colors.
- **Reference code:** all panels and the chrome are on the kit. Copy from `daemons_panel.rs` (inline form), `projects_panel.rs` (list with row menus), `processes_panel_view.rs` (filters, selection, inline confirmation), `worktree_form.rs` (floating form) and `centre.rs` (tabs, dropdown with live data). Do not add hex literals outside `theme.rs`, nor text fields built from `key_char`.
- **Icons (`gpui_kit::assets::IconName`):** use `Icon::new(IconName::...)`, sized with `.xsmall()`/`.small()` or `.size(...)`, never raw string names.
  - `IconName` names all ~1,800 Lucide icons but only ~101 are embedded (`default-icons.txt` in `gpui-kit-assets`). Any other one compiles and **draws nothing** until it is listed in `ExtraIcons` (`crates/trm-ui/src/icons.rs`).
  - For custom brand/domain SVGs, store them in a dedicated folder using `currentColor` fills/strokes and expose them with `icon_named!` (or `Icon::data` for dynamic SVGs).
- **Lean VT core:** keep `alacritty_terminal` grid rendering lean; rich UI/UX belongs around the terminal in `gpui-component` panels and chrome.

## Need -> kit component

Modules of `gpui_kit::component`:

| Need | Component |
|---|---|
| Action, icon button, busy button | `button::Button` (`.primary()`, `.ghost()`, `.danger()`, `.icon()`, `.tooltip()`, `.loading()`) |
| One of 2-3 choices | `button::ButtonGroup`, `radio` |
| One of many choices | `select::Select`; `combobox` when it needs search |
| Text field | `input::{Input, InputState}`; `NumberInput` for numbers |
| Labelled fields with help or error | `form::{v_form, field}` |
| On/off option | `checkbox::Checkbox`; `switch::Switch` when it applies at once |
| Rows with selection or search | `list::{List, ListItem}` |
| Hierarchy (files, projects) | `tree::{tree, TreeState}` |
| Columns, sorting | `table` |
| Tabs | `tab::{TabBar, Tab}` |
| Modal | `workbench/floating_panel.rs` (on `dialog`); `controls::confirm_card` inline for destructive confirmations. `AlertDialog` takes Enter as "yes" even with Cancel focused |
| Contextual actions, dropdown | `menu::DropdownMenu` on a `Button`, `popover::Popover` |
| Search and run a command | `command::{Command, CommandState}` |
| Hint, full text of something truncated | `.tooltip(...)` of the control, `tooltip::Tooltip` |
| Message inside a panel | `alert::Alert` (`warning`, `error`, `.on_close()`) |
| Transient message | `notification::Notification` |
| Status label, counter | `tag::Tag`, `badge::Badge` |
| No data | `empty::Empty` with one primary action |
| Loading | `spinner::Spinner` in place, `skeleton::Skeleton` for rows |
| Bottom bar, action strip | `status_bar::StatusBar`, `toolbar::Toolbar` |
| Scrolling area | `scroll::ScrollableElement` (`.overflow_y_scrollbar()`) |

## Modes

1. **Build:** a new workbench panel, modal, toolbar or reusable GPUI element. Pick direction, tokens and `IconName` icons first, then layout and states.
2. **Theme:** centralize or extend `trm-ui` theme tokens (`Theme::change(ThemeMode::Dark | Light, ...)`, semantic overrides, VT palette harmony). Follow section 6 of [references/craft-reference.md](references/craft-reference.md).
3. **Redesign:** improve the hierarchy, density or flow of an existing panel, not just its padding. They already use the kit and `cx.theme()`: keep it that way, and keep functions and shortcuts unless asked.
4. **Audit:** read-only design review of `trm-ui` files, reported as `file:line — [category] issue → fix` by severity. A diff or PR goes to `review`.

## Steps

1. **Read before designing.** Check `crates/trm-ui/src/theme.rs`, `crates/trm-ui/src/palette.rs`, `crates/trm-ui/src/workbench/catalogue.rs` and the target panel. Read `workbench/controls.rs` too, and list which shared control or kit component covers each part of the design.
2. **Decide the direction** in four lines before code: font pairing/sizes, palette (`ThemeMode`, neutral ramp, single accent, semantic states), surface/depth strategy (tonal steps + hairline borders, low noise), layout with the one primary action per panel. Read [references/craft-reference.md](references/craft-reference.md) for GPUI token patterns, typography, states and WCAG 2.2 AA numbers.
3. **Show a before and after plan** for Redesign and Theme when many panels or `theme.rs` colors change.
4. **Implement** from tokens upward: `theme.rs` → reusable `IntoElement` helpers → `icons.rs` if an icon is not in the default set → panel layouts. Start a panel from the template in section 9 of the reference. Leave unrelated files untouched. For a whole panel, or an audit across several panels, you may hand each panel to one `design-engineer` subagent; keep the shared files (`theme.rs`, `controls.rs`, `icons.rs`) in a single pair of hands. Small changes stay here. If you already are `design-engineer`, do the work yourself.
5. **Design every state & resize range:** hover, focus-visible, active, disabled, loading, empty (with concrete CTA), error (plain cause + recovery, never color alone), long/missing paths or names, and narrow/split dock widths (never clip primary actions or overflow horizontally).
6. **Verify** after the last edit:
   - Windows native (use `</dev/null` from non-interactive WSL):
     - `cargo.exe test -p trm-ui --target-dir 'C:\cargo-target\trm'`
     - `cargo.exe clippy -p trm-ui --all-targets --target-dir 'C:\cargo-target\trm' -- -D warnings`
     - `cargo.exe build -p trm-ui --target-dir 'C:\cargo-target\trm'`
   - Test interactions with `#[gpui_kit::test]` in a `mod tests` inside `src/` (binary crate: `crates/trm-ui/tests/` cannot reach its code). Section 7 of the reference lists the helpers. A new focusable surface needs a test that its keys do not reach the shell.
   - Check contrast on every foreground/background pair (>= 4.5:1 body text, >= 3:1 icons/control borders/large text) and add new pairs to the contrast test in `theme.rs`. Check keyboard navigation.
   - Look at the rendered app in an isolated copy (section 7 of the reference), including menus, questions and the narrowest dock. Do not touch the user's window or daemon: ask before `./scripts/ui-restart.sh` or `./scripts/dev-restart.sh`. If you could not render it, say so explicitly.
7. **Report**, shaped like [evals/output.example.md](evals/output.example.md): mode, direction, files changed, contrast results, verification commands and whether the result was rendered.

## Look and feel (Precision Technical / Dev Tool)

- Avoid the AI look: purple-to-cyan gradients, neon glows, heavy drop shadows, glass cards, centered pyramids, emoji decoration (`✨`, `🚀`), generic filler copy.
- High-signal dark zinc/graphite surfaces with 3–6% tonal steps and hairline borders; one crisp signal accent (e.g., active focus blue); VT colors stay balanced against the terminal canvas.
- Monospace (`Cascadia Mono`, `tabular-nums`) for terminal text, IDs, timestamps, git SHAs and metrics; tight 4px/8px spacing rhythm.
- Specific microcopy ("Restart session", "Open folder"), never "OK" or "Submit".
- WCAG 2.2 AA contrast and full keyboard operability.

## Gotchas

- Never pass `CARGO_TARGET_DIR` expecting `cargo.exe` to read it from WSL; always pass `--target-dir 'C:\cargo-target\trm'`.
- Do not upgrade `gpui` / `gpui-component` / `gpui-kit` separately; `gpui-kit` is pinned as one unit (`=1.0.0`).
- `Theme::change(ThemeMode::Dark, None, cx)` alone gives the kit's default colors, not ours. Tests that render panels call `theme::install(cx)` after `gpui_kit::init(cx)`.
- **Keys bubble from docked panels to `TerminalView::on_key`, which types them into the shell.** It leaves them alone only while a kit `Input` has the focus. For any other focused control the panel must stop them, but never while an `Input` is focused: that also drops its text. `controls::panel_root` (or `keep_control_keys` in a custom root) does both; a handler for Escape goes on a child of that root, because the root's own listener runs first. Wrap inline forms in `.focus_trap(...)` so Tab cannot reach the terminal, and give the focus back when the form closes. Models: `daemons_panel.rs` and the keyboard tests in `main.rs`.
- Kit behaviors that are easy to get wrong (menus, tabs, palette, tints) are in section 10 of [references/craft-reference.md](references/craft-reference.md).
- Kit controls need `component::Root` as the window's root view; without it `window.has_focused_input` panics.
- Custom SVGs without `currentColor` cannot be tinted by `.text_color(cx.theme()....)`.
- Non-visual transport/state refactoring in `client.rs` or `transport.rs` goes to `refactor`.
