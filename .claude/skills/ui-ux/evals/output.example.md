**Mode:** Redesign (workbench panels & icon adoption).

**Direction:** monospace `Cascadia Mono` for terminal/IDs/paths with tight uppercase section labels; dark zinc surface ramp via `cx.theme()` with one blue focus accent; depth from 3–6% tonal steps and hairline `theme.border` lines; one primary action per panel.

**Changed:** centralized theme overrides after `Theme::change(ThemeMode::Dark, None, cx)` in `crates/trm-ui/src/main.rs`; replaced `PanelEntry.icon: &'static str` with `gpui_kit::assets::IconName` in `crates/trm-ui/src/workbench/catalogue.rs`; migrated `projects_panel.rs` and `agents_panel.rs` off hardcoded hex constants and text-only buttons.

**Contrast:** `TEXT_PRIMARY` on dark surface 13.8:1; `TEXT_MUTED` on sidebar 5.9:1; focus accent icon on surface 4.7:1.

**Verification:** `cargo.exe test -p trm-ui --target-dir 'C:\cargo-target\trm'` passed, `cargo.exe clippy -p trm-ui --all-targets --target-dir 'C:\cargo-target\trm' -- -D warnings` clean, `cargo.exe build -p trm-ui --target-dir 'C:\cargo-target\trm'` OK.

**Rendered:** not verified visually in this session (headless WSL environment); launch with `./scripts/dev-restart.sh` on Windows to inspect icon sizing and focus rings.
