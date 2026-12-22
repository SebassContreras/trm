# GPUI UI/UX Craft Reference (`trm-ui`)

Reference patterns for **GPUI 0.3 + `gpui-kit` 1.0 (`gpui-component` + `assets`)** paired with [SKILL.md](../SKILL.md).

## 1. Semantic Theme Tokens (`cx.theme()`)

Stop scattering `u32` hex constants across `main.rs`, `changes.rs` and panels. Query semantic tokens dynamically inside `render` so theme switches and overrides cascade automatically:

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

For `trm-ui` specifically:
- **Canvas & chrome:** derive bar, sidebar, active tab, and palette surfaces from `cx.theme()` (or a single `theme.rs` / `Theme::global_mut(cx)` override layer called right after `Theme::change(ThemeMode::Dark, None, cx)` in `main.rs:99`).
- **VT terminal palette:** keep ANSI 16-color/VT colors isolated in `crates/trm-ui/src/palette.rs`, tuned to read cleanly against the terminal background.
- **No hex literals in panels:** migrate `BAR_COLOR`, `SIDEBAR_COLOR`, `PALETTE_COLOR`, `BORDER_COLOR`, `TEXT_MUTED`, etc. (`main.rs:71-88`) and diff colors (`changes.rs:86-89`) into the single theme source when touched.

## 2. Icons (`IconName` & custom SVGs)

`gpui-kit` enables `assets`, which ships `IconName` (~101 baseline component icons) without bloating the binary with all ~1,800 upstream SVGs:

```rust
use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme, Icon};

Icon::new(IconName::Folder)
    .size(rems(0.9))
    .text_color(cx.theme().muted_foreground)
```

- **Typed catalogue icons:** replace `PanelEntry.icon: &'static str` in `crates/trm-ui/src/workbench/catalogue.rs:56` with `IconName` (or a small enum mapping cleanly to `IconName` / custom icons) so the compiler catches missing icons.
- **Custom SVGs:** keep brand/domain icons in a dedicated assets folder using `currentColor` for `fill`/`stroke`, and ingest them with `icon_named!` (or load dynamic SVG bytes via `Icon::data`).
- **Binary hygiene:** add only the icons you actually use instead of bundling the entire upstream SVG set globally.

## 3. Typography, Spacing & Depth (Dev Tool Aesthetic)

- **Spacing grid:** lock padding, gaps and heights to `4, 8, 12, 16, 24, 32` px (`px(4.0)`, `px(8.0)`, etc.).
- **Hierarchy:** separate panel titles, section labels and metadata using weight + contrast (`foreground` vs `muted_foreground`) and subtle uppercase micro-labels instead of large size jumps.
- **Monospace data:** use `Cascadia Mono` with tabular alignment for terminal output, timestamps, PIDs, ports, git SHAs and cron schedules.
- **Depth:** use 3–6% tonal surface shifts and `1px` hairline borders (`border_color(theme.border)`); avoid stacked heavy shadows or borders around every nested row.
- **Focus & active states:** visible focus ring using the single accent token (`theme.accent` / `focus`), never obscured by headers or scroll containers.

## 4. Responsive Layout in GPUI (`DockArea` & Container Width)

Desktop windows and docked panels are resized continuously. Do **not** assume a fixed width or web CSS media queries:

- **Workspace shell (`DockArea` + `DockSkin`):** let `gpui_kit::component::dock::DockArea` own splitters, drag/resize handles, collapsing edge docks, and persistent layout bounds (`crates/trm-ui/src/workbench/layout_math.rs`, `layout_persistence.rs`).
- **Container-width adaptation:** react to a panel's **own available width** (`container_query` / measured bounds), not only the outer window width, because a side dock can be narrow even on a 4K monitor.
  - Wide panel: icon + label + inline metadata/actions.
  - Medium panel: icon + truncated label; secondary metadata moves to subtitle or tooltip.
  - Narrow panel: compact icon-only controls (keeping `>= 24x24 px` hit target + accessible label/tooltip) or stacked vertical rows.
- **Flex overflow rule (critical):** every flexible row child holding text or paths must chain **`.flex_1().min_w(px(0.))`** before `.truncate()` / ellipsis; without `min_w(px(0.))`, long WSL paths or branch names push siblings off-screen.
- **Wrapping toolbars:** use `.flex_wrap()` on secondary filter/tag/button strips so controls wrap cleanly instead of clipping at narrow dock widths.
- **DPI & terminal grid:** use logical `px(...)` / `rems(...)` so GPUI scales across Windows DPI settings; preserve `MIN_COLS` / `MIN_ROWS` (`main.rs:66-67`) so the `alacritty_terminal` pane stays usable during aggressive resizing.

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

1. **Three layers:** raw palette values → semantic `Theme` roles (`background`, `surface`, `foreground`, `muted_foreground`, `border`, `accent`, `danger`) → optional component helpers. Panels read semantic roles only.
2. **One source of truth:** apply `trm` overrides in one place right after `Theme::change(ThemeMode::Dark, None, cx)` (`main.rs:99`).
3. **Verify contrast in both modes** if light mode is added: `foreground` and `muted_foreground` on canvas/surface (>= 4.5:1), accent on surface (>= 3:1 for controls/icons, >= 4.5:1 for text), status colors on surface.
4. **Audit hardcoded colors:** grep `crates/trm-ui/src/` for `0x[0-9a-fA-F]{6}` and `rgb(`; map each to a semantic token or VT palette constant.

## 7. Testing GPUI Interfaces

- Use `#[gpui::test]` with `TestAppContext` and `VisualTestContext` to test interactions, focus, keyboard shortcuts, and entity state transitions without launching a real GPU window.
- Keep service/transport traits injectable so UI tests stay fast and deterministic.
- Verify real visual output natively on Windows (`cargo.exe run -p trm-ui --target-dir 'C:\cargo-target\trm'` or `./scripts/dev-restart.sh`).

## 8. Accessibility Numbers (WCAG 2.2 AA)

- Contrast: **>= 4.5:1** for normal text; **>= 3:1** for large text, icons and interactive control borders.
- Pointer targets: at least **24x24 px** for icon buttons/controls.
- Keyboard-first: every panel action reachable by keyboard with logical focus order and visible focus state.
- Never convey agent status, git state or errors by color alone (always pair with an `IconName` icon and/or concise text label).
