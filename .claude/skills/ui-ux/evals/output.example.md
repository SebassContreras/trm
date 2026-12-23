**Mode:** Redesign (`files_panel.rs`).

**Direction:** `Cascadia Mono` throughout, group labels with `section_heading`; dark zinc surfaces from `cx.theme()` with one blue accent for focus; depth from tonal steps and hairline `theme.border` lines; one primary action per panel.

**Changed:** `files_panel.rs` uses `panel_root`, `row_button` and `viewer_header`; `FileSymlink` added to `ExtraIcons` in `icons.rs`. Kept as `div()`: the preview lines, which are plain text with no control.

**Contrast:** text on panel 14.2:1; muted text on bar 5.4:1; control border on panel 3.4:1.

**Verification:** `cargo.exe test -p trm-ui --target-dir 'C:\cargo-target\trm'` passed, `cargo.exe clippy -p trm-ui --all-targets --target-dir 'C:\cargo-target\trm' -- -D warnings` clean, `cargo.exe build -p trm-ui --target-dir 'C:\cargo-target\trm'` OK.

**Rendered:** seen in an isolated copy with its own daemon: list, narrow dock and preview. Not seen: the error state.
