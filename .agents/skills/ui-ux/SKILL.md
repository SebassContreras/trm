---
name: ui-ux
description: Designs, builds and reworks trm-ui desktop interfaces on GPUI 0.3 and gpui-kit 1.0 (gpui-component + assets): semantic Theme tokens via cx.theme(), light/dark themes, IconName and custom SVG icons (icon_named!), responsive DockArea/container-width layouts, workbench panels, states, contrast and accessibility, plus #[gpui::test] checks. Use when asked to "improve the UI/UX", "unify the color palette", "add icons", "make it responsive on resize", "redesign a workbench panel" or "audit the visual design". Do not use for non-visual Rust refactoring (use refactor), diffs or PR reviews (use review), or daemon/PTY E2E tests (delegate to qa-engineer).
---

# UI/UX (trm-ui / GPUI 0.3 + gpui-kit 1.0)

Produces deliberate, cohesive, high-performance desktop UI inside `trm-ui` using **native GPUI + `gpui-kit` primitives, semantic `Theme` tokens, and `IconName` assets**—never scattered hardcoded `u32` hex constants or web CSS habits.

## Structure & GPUI rules

- **Stack:** `gpui-kit = "=1.0.0"` (`gpui-pre`, `component`, `assets` — pinned as one unit), `gpui 0.3`, `gpui-component 1.0`, `alacritty_terminal 0.26`. Font baseline: `Cascadia Mono` (`crates/trm-ui/src/main.rs:52`).
- **Responsive layout (desktop / dock resizing):** GPUI has no CSS media queries. Use **`DockArea` / `DockSkin`** splitters and collapsing edge docks (`trm-ui/src/workbench/`), **container-width conditions / `container_query`** (adapt to the panel's own width, not only outer window width), and flex constraints (`.flex_1().min_w(px(0.)).truncate()`, `flex_wrap()`, bounded `min_w`/`max_w`). Follow section 4 of [references/craft-reference.md](references/craft-reference.md).
- **Frame budget:** GPUI renders like a game engine (~8.33 ms / 120 FPS). Keep `Render::render` fast and allocation-light; call `cx.notify()` only on entities (`Entity<T>`) whose state changed.
- **Container vs. presenter:** workbench panels (`crates/trm-ui/src/workbench/*.rs`) coordinate `Entity<T>` state and actions; reusable visual pieces live in shared helpers (e.g., `cards.rs`, `workbench/mod.rs`) as stateless `IntoElement` builders.
- **Tokens only (`cx.theme()`):** read semantic `Hsla` colors from `cx.theme()` (`surface`, `foreground`, `muted_foreground`, `border`, `accent`, `danger`, etc.) and `cx.theme().tokens` instead of adding new hardcoded `u32` hex constants. Known legacy hex colors to migrate when touched: `crates/trm-ui/src/main.rs:71-88,1122-1125` and `crates/trm-ui/src/changes.rs:86-89`. Keep `crates/trm-ui/src/palette.rs` dedicated to VT terminal ANSI colors.
- **Icons (`gpui_kit::assets::IconName`):** use `Icon::new(IconName::...)` with `.text_color(cx.theme()....)` and `rems(...)`/`px(...)` sizing instead of text-only action buttons (`small_button` in `workbench/mod.rs:58-73`) or raw string icon names (`PanelEntry.icon: &'static str` in `workbench/catalogue.rs:56-213`).
  - Default `gpui-component` bundle embeds a lean baseline (~101 icons). Opt into extra assets only intentionally to keep binary size small.
  - For custom brand/domain SVGs, store them in a dedicated folder using `currentColor` fills/strokes and expose them with `icon_named!` (or `Icon::data` for dynamic SVGs).
- **Lean VT core:** keep `alacritty_terminal` grid rendering lean; rich UI/UX belongs around the terminal in `gpui-component` panels and chrome.

## Modes

1. **Build:** a new workbench panel, modal, toolbar or reusable GPUI element. Pick direction, tokens and `IconName` icons first, then layout and states.
2. **Theme:** centralize or extend `trm-ui` theme tokens (`Theme::change(ThemeMode::Dark | Light, ...)`, semantic overrides, VT palette harmony). Follow section 6 of [references/craft-reference.md](references/craft-reference.md).
3. **Redesign:** upgrade an existing panel (`projects_panel.rs`, `agents_panel.rs`, `git_panel.rs`, `cron_panel.rs`, `files_panel.rs`, `settings_panel.rs`, `centre.rs`). Migrate hardcoded hex colors to `cx.theme()`, replace text-only buttons with clear `IconName` + concise labels, and improve hierarchy/density—not just padding tweaks.
4. **Audit:** read-only design review of `trm-ui` files, reported as `file:line — [category] issue → fix` by severity. A diff or PR goes to `review`.

## Steps

1. **Read before designing.** Check `crates/trm-ui/src/main.rs` (`Theme::change`, constants), `crates/trm-ui/src/palette.rs`, `crates/trm-ui/src/workbench/catalogue.rs` and the target panel. Note any existing hardcoded hex values and unused `IconName` opportunities.
2. **Decide the direction** in four lines before code: font pairing/sizes, palette (`ThemeMode`, neutral ramp, single accent, semantic states), surface/depth strategy (tonal steps + hairline borders, low noise), layout with the one primary action per panel. Read [references/craft-reference.md](references/craft-reference.md) for GPUI token patterns, typography, states and WCAG 2.2 AA numbers.
3. **Show a before and after plan** for Redesign and Theme when many panels or `main.rs` constants change.
4. **Implement** from tokens upward: centralized theme setup/overrides → reusable `IntoElement` helpers → `IconName` adoption in `catalogue.rs`/panels → panel layouts. Migrate hardcoded hex values in files you touch; leave unrelated files untouched.
5. **Design every state & resize range:** hover, focus-visible, active, disabled, loading, empty (with concrete CTA), error (plain cause + recovery, never color alone), long/missing paths or names, and narrow/split dock widths (never clip primary actions or overflow horizontally).
6. **Verify** after the last edit:
   - Windows native (use `</dev/null` from non-interactive WSL):
     - `cargo.exe test -p trm-ui --target-dir 'C:\cargo-target\trm'`
     - `cargo.exe clippy -p trm-ui --all-targets --target-dir 'C:\cargo-target\trm' -- -D warnings`
     - `cargo.exe build -p trm-ui --target-dir 'C:\cargo-target\trm'`
   - Prefer `#[gpui::test]` + `VisualTestContext` for interactive UI state tests where applicable (`crates/trm-ui/tests/` is ready for integration tests).
   - Check contrast on every foreground/background/accent pair (>= 4.5:1 body text, >= 3:1 icons/borders/large text) and keyboard navigation.
   - Launch and visually inspect the rendered app (`./scripts/dev-restart.sh` or `cargo.exe run -p trm-ui --target-dir 'C:\cargo-target\trm'`). If you could not render it, say so explicitly.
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
- `crates/trm-ui/src/main.rs` calls `Theme::change(ThemeMode::Dark, None, cx)`, so custom hardcoded hex constants ignore theme changes unless moved to `Theme` tokens.
- Custom SVGs without `currentColor` cannot be tinted by `.text_color(cx.theme()....)`.
- Non-visual transport/state refactoring in `client.rs` or `transport.rs` goes to `refactor`.
