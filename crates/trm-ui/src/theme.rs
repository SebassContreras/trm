//! The only place where the app's colors are defined.
//!
//! [`install`] writes the palette into the `gpui-component` theme, so views read
//! `cx.theme()` and kit components match them. Colors with a meaning the kit has no token
//! for (git, agent modes) are constants here. ANSI terminal colors live in `palette.rs`.

use std::rc::Rc;

use gpui_kit::{
    App,
    component::{Theme, ThemeMode},
};

use crate::FONT_FAMILY;

// Surfaces, from the panel background up.
pub const SIDEBAR_COLOR: u32 = 0x161618;
pub const TAB_ACTIVE_COLOR: u32 = 0x1d1d21;
pub const BAR_COLOR: u32 = 0x202024;
pub const PALETTE_COLOR: u32 = 0x26262b;
pub const DIVIDER_COLOR: u32 = 0x2a2a30;

// Hairlines between surfaces.
pub const UNFOCUSED_BORDER: u32 = 0x28282d;
pub const BORDER_COLOR: u32 = 0x2c2c32;
/// Outline of text fields and buttons, which has to be seen (>= 3:1 on every panel surface).
const CONTROL_BORDER: u32 = 0x6b6b76;
const CONTROL_HOVER: u32 = 0x33333a;
const CONTROL_ACTIVE: u32 = 0x3d3d45;

pub const TEXT_PRIMARY: u32 = 0xe4e4e7;
pub const TEXT_COLOR: u32 = 0x9ca3af;
/// Muted text meeting WCAG AA (>= 4.5:1) against dark zinc surfaces.
pub const TEXT_MUTED: u32 = 0x8e95a2;
const WHITE: u32 = 0xffffff;

/// The accent: focus rings, selection and checked controls.
pub const FOCUS_COLOR: u32 = 0x3b82f6;
/// The accent as text.
const LINK_COLOR: u32 = 0x60a5fa;
/// The accent under white text, dark enough for WCAG AA.
const PRIMARY_BUTTON: u32 = 0x2563eb;
const PRIMARY_BUTTON_HOVER: u32 = 0x1d4ed8;
const PRIMARY_BUTTON_ACTIVE: u32 = 0x1e40af;

pub const SUCCESS_COLOR: u32 = 0x22c55e;
pub const WARNING_COLOR: u32 = 0xeab308;
/// Error text.
const ERROR_COLOR: u32 = 0xf87171;
/// Under the white text of a button that destroys something; too dark to be text itself.
pub const DANGER_COLOR: u32 = 0xdc2626;
const DANGER_BUTTON_HOVER: u32 = 0xb91c1c;
const DANGER_BUTTON_ACTIVE: u32 = 0x991b1b;

// Git: what the focused pane works on.
pub const WORKTREE_FG: u32 = 0xf0c987;
pub const WORKTREE_BG: u32 = 0x2b251b;
pub const WORKTREE_BORDER: u32 = 0x6b5635;
pub const WORKTREE_HOVER: u32 = 0x383022;
pub const BRANCH_FG: u32 = 0x93c5fd;
pub const BRANCH_BG: u32 = 0x1a273b;
pub const BRANCH_BORDER: u32 = 0x2f5387;
pub const DETACHED_FG: u32 = 0xf0a090;
pub const DETACHED_BG: u32 = 0x332220;
pub const DETACHED_BORDER: u32 = 0x73443c;
pub const DIRTY_COLOR: u32 = 0xe2c08d;
pub const STASH_COLOR: u32 = 0xc4b5fd;
pub const AHEAD_COLOR: u32 = 0x73c991;
pub const BEHIND_COLOR: u32 = 0xf0a090;

// Git: changed files and diff lines.
pub const CHANGE_MODIFIED: u32 = 0xe2c08d;
pub const CHANGE_ADDED: u32 = 0x73c991;
pub const CHANGE_DELETED: u32 = 0xe5705c;
pub const CHANGE_RENAMED: u32 = 0x6aa3e8;
pub const DIFF_HUNK: u32 = 0x6aa3e8;
pub const DIFF_ADDED_FG: u32 = 0x9be0ae;
pub const DIFF_ADDED_BG: u32 = 0x1f3a28;
pub const DIFF_REMOVED_FG: u32 = 0xf0a090;
pub const DIFF_REMOVED_BG: u32 = 0x442522;

// Agents: model and effort badges.
pub const MODEL_COLOR: u32 = 0xb374e0;
pub const EFFORT_LOW: u32 = 0x4caf50;
pub const EFFORT_MEDIUM: u32 = 0xe0b84c;
pub const EFFORT_HIGH: u32 = 0xe88940;
pub const EFFORT_XHIGH: u32 = 0xe05252;
pub const EFFORT_MAX: u32 = 0xb374e0;

// Agents: their logos, in the colors of the official files, which must not be changed.
pub const CLAUDE_LOGO: u32 = 0xd97757;
pub const ANTIGRAVITY_LOGO: u32 = WHITE;
pub const OPENCODE_LOGO: u32 = 0xeeeeee;

/// An agent that waits for its subagents, apart from the blue of one that works itself.
pub const SUBAGENTS_COLOR: u32 = 0xc084fc;
/// An agent that waits for the commands it left in the background.
pub const SHELLS_COLOR: u32 = 0x22d3ee;

/// Tint of an agent card for the mode the agent runs in.
pub struct ModeTint {
    pub bg: u32,
    pub bg_focused: u32,
    pub border: u32,
    pub border_focused: u32,
}

pub const MODE_PLAN: ModeTint = ModeTint {
    bg: 0x172130,
    bg_focused: 0x1b283b,
    border: 0x294163,
    border_focused: FOCUS_COLOR,
};
pub const MODE_ACCEPT_EDITS: ModeTint = ModeTint {
    bg: 0x18251e,
    bg_focused: 0x1d2e25,
    border: 0x2c4b39,
    border_focused: 0x3d7a58,
};
pub const MODE_AUTO: ModeTint = ModeTint {
    bg: 0x221b2b,
    bg_focused: 0x292034,
    border: 0x3f2e54,
    border_focused: 0x8656a8,
};
pub const MODE_OTHER: ModeTint = ModeTint {
    bg: 0x262018,
    bg_focused: 0x2e261b,
    border: 0x4a3b26,
    border_focused: 0xb08a3b,
};

/// Switches to the dark theme with the app's own font, surfaces, text and accent. Everything
/// else keeps the library's default.
pub fn install(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    let mut config = (*Theme::global(cx).dark_theme).clone();
    config.font_family = Some(FONT_FAMILY.into());
    config.mono_font_family = Some(FONT_FAMILY.into());
    let colors = &mut config.colors;
    for (slot, color) in [
        (&mut colors.background, SIDEBAR_COLOR),
        (&mut colors.popover, SIDEBAR_COLOR),
        (&mut colors.list, SIDEBAR_COLOR),
        (&mut colors.muted, TAB_ACTIVE_COLOR),
        (&mut colors.secondary, BAR_COLOR),
        (&mut colors.secondary_hover, DIVIDER_COLOR),
        (&mut colors.secondary_active, PALETTE_COLOR),
        (&mut colors.accent, DIVIDER_COLOR),
        (&mut colors.border, BORDER_COLOR),
        (&mut colors.input, CONTROL_BORDER),
        (&mut colors.tab_bar, BAR_COLOR),
        (&mut colors.tab, BAR_COLOR),
        (&mut colors.tab_foreground, TEXT_COLOR),
        (&mut colors.tab_active, SIDEBAR_COLOR),
        (&mut colors.tab_active_foreground, TEXT_PRIMARY),
        (&mut colors.status_bar, BAR_COLOR),
        (&mut colors.status_bar_border, BORDER_COLOR),
        (&mut colors.button, PALETTE_COLOR),
        (&mut colors.button_hover, CONTROL_HOVER),
        (&mut colors.button_active, CONTROL_ACTIVE),
        (&mut colors.foreground, TEXT_PRIMARY),
        (&mut colors.popover_foreground, TEXT_PRIMARY),
        (&mut colors.secondary_foreground, TEXT_PRIMARY),
        (&mut colors.accent_foreground, TEXT_PRIMARY),
        (&mut colors.muted_foreground, TEXT_COLOR),
        (&mut colors.primary, FOCUS_COLOR),
        (&mut colors.primary_hover, PRIMARY_BUTTON),
        (&mut colors.primary_active, PRIMARY_BUTTON_HOVER),
        (&mut colors.primary_foreground, WHITE),
        (&mut colors.button_primary, PRIMARY_BUTTON),
        (&mut colors.button_primary_hover, PRIMARY_BUTTON_HOVER),
        (&mut colors.button_primary_active, PRIMARY_BUTTON_ACTIVE),
        (&mut colors.ring, FOCUS_COLOR),
        (&mut colors.caret, FOCUS_COLOR),
        (&mut colors.link, LINK_COLOR),
        (&mut colors.success, SUCCESS_COLOR),
        (&mut colors.success_foreground, SIDEBAR_COLOR),
        (&mut colors.warning, WARNING_COLOR),
        (&mut colors.warning_foreground, SIDEBAR_COLOR),
        (&mut colors.danger, ERROR_COLOR),
        (&mut colors.danger_foreground, SIDEBAR_COLOR),
        (&mut colors.button_danger, DANGER_COLOR),
        (&mut colors.button_danger_hover, DANGER_BUTTON_HOVER),
        (&mut colors.button_danger_active, DANGER_BUTTON_ACTIVE),
        (&mut colors.button_danger_foreground, WHITE),
    ] {
        *slot = Some(format!("#{color:06x}").into());
    }
    Theme::update(cx, |theme| theme.apply_config(&Rc::new(config)));
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Hsla, Rgba, TestAppContext, component::ActiveTheme as _, rgb};

    use super::*;

    #[gpui_kit::test]
    fn components_use_the_panel_colors(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(cx);
            let theme = cx.theme();
            let color = |hex| Hsla::from(rgb(hex));
            assert!(theme.is_dark());
            assert_eq!(theme.background, color(SIDEBAR_COLOR));
            assert_eq!(theme.border, color(BORDER_COLOR));
            assert_eq!(theme.ring, color(FOCUS_COLOR));
            assert_eq!(theme.font_family, FONT_FAMILY);
        });
    }

    fn luminance(color: Rgba) -> f32 {
        let linear = |c: f32| {
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
    }

    /// WCAG contrast of `front` over the opaque `back`.
    fn contrast(front: Hsla, back: Hsla) -> f32 {
        let (a, b) = (luminance(back.blend(front).into()), luminance(back.into()));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[gpui_kit::test]
    fn the_theme_meets_wcag_aa(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(cx);
            let t = cx.theme();
            let field = t.secondary.blend(t.input_background());
            let mut failures = Vec::new();
            let mut check = |name: &str, front: Hsla, back: Hsla, least: f32| {
                let ratio = contrast(front, back);
                println!("{name}: {ratio:.2}:1");
                if ratio < least {
                    failures.push(format!("{name}: {ratio:.2}:1, needs {least}:1"));
                }
            };
            for (surface, back) in [("panel", t.background), ("card", t.secondary)] {
                for (name, front) in [
                    ("text", t.foreground),
                    ("muted text", t.muted_foreground),
                    ("link", t.link),
                    ("success", t.success),
                    ("warning", t.warning),
                    ("error", t.danger),
                ] {
                    check(&format!("{name} on {surface}"), front, back, 4.5);
                }
                check(&format!("focus ring on {surface}"), t.ring, back, 3.0);
                check(&format!("control border on {surface}"), t.input, back, 3.0);
            }
            check("text in a field", t.foreground, field, 4.5);
            check("placeholder in a field", t.muted_foreground, field, 4.5);
            for (name, back) in [
                ("button", t.button),
                ("hovered button", t.button_hover),
                ("pressed button", t.button_active),
            ] {
                check(name, t.button_foreground, back, 4.5);
            }
            for (name, back) in [
                ("primary button", t.button_primary),
                ("hovered primary button", t.button_primary_hover),
                ("pressed primary button", t.button_primary_active),
            ] {
                check(name, t.button_primary_foreground, back, 4.5);
            }
            for (name, back) in [
                ("danger button", t.button_danger),
                ("hovered danger button", t.button_danger_hover),
                ("pressed danger button", t.button_danger_active),
            ] {
                check(name, t.button_danger_foreground, back, 4.5);
            }
            for (name, back) in [
                ("hovered row", t.secondary_hover),
                ("selected row", t.secondary_active),
            ] {
                check(&format!("text on a {name}"), t.foreground, back, 4.5);
                check(
                    &format!("muted text on a {name}"),
                    t.muted_foreground,
                    back,
                    4.5,
                );
                for (state, front) in [
                    ("working", t.primary),
                    ("done", t.success),
                    ("waiting", t.warning),
                    ("rate limited", t.danger),
                ] {
                    check(&format!("{state} agent on a {name}"), front, back, 3.0);
                }
            }
            let fixed = |hex: u32| Hsla::from(rgb(hex));
            for (name, front, back) in [
                ("worktree", WORKTREE_FG, WORKTREE_BG),
                ("hovered worktree", WORKTREE_FG, WORKTREE_HOVER),
                ("branch", BRANCH_FG, BRANCH_BG),
                ("detached head", DETACHED_FG, DETACHED_BG),
                ("changed files", DIRTY_COLOR, BAR_COLOR),
                ("stashes", STASH_COLOR, BAR_COLOR),
                ("commits ahead", AHEAD_COLOR, BAR_COLOR),
                ("commits behind", BEHIND_COLOR, BAR_COLOR),
                ("modified file", CHANGE_MODIFIED, PALETTE_COLOR),
                ("added file", CHANGE_ADDED, PALETTE_COLOR),
                ("deleted file", CHANGE_DELETED, PALETTE_COLOR),
                ("renamed file", CHANGE_RENAMED, PALETTE_COLOR),
                ("diff hunk", DIFF_HUNK, SIDEBAR_COLOR),
                ("added line", DIFF_ADDED_FG, DIFF_ADDED_BG),
                ("removed line", DIFF_REMOVED_FG, DIFF_REMOVED_BG),
                ("model", MODEL_COLOR, SIDEBAR_COLOR),
                ("low effort", EFFORT_LOW, SIDEBAR_COLOR),
                ("medium effort", EFFORT_MEDIUM, SIDEBAR_COLOR),
                ("high effort", EFFORT_HIGH, SIDEBAR_COLOR),
                ("xhigh effort", EFFORT_XHIGH, SIDEBAR_COLOR),
                ("max effort", EFFORT_MAX, SIDEBAR_COLOR),
            ] {
                check(name, fixed(front), fixed(back), 4.5);
            }
            for (name, mode) in [
                ("plan", MODE_PLAN),
                ("accept-edits", MODE_ACCEPT_EDITS),
                ("auto", MODE_AUTO),
                ("other", MODE_OTHER),
            ] {
                for back in [fixed(mode.bg), fixed(mode.bg_focused)] {
                    check(&format!("text on a {name} card"), t.foreground, back, 4.5);
                    check(&format!("status on a {name} card"), t.primary, back, 3.0);
                    check(&format!("close on a {name} card"), t.danger, back, 3.0);
                    let subagents = fixed(SUBAGENTS_COLOR);
                    check(&format!("subagents on a {name} card"), subagents, back, 3.0);
                    let shells = fixed(SHELLS_COLOR);
                    check(&format!("shells on a {name} card"), shells, back, 3.0);
                }
            }
            for (name, logo) in [
                ("claude logo", CLAUDE_LOGO),
                ("antigravity logo", ANTIGRAVITY_LOGO),
                ("opencode logo", OPENCODE_LOGO),
                ("agent waiting for subagents", SUBAGENTS_COLOR),
                ("agent waiting for shells", SHELLS_COLOR),
            ] {
                for back in [BAR_COLOR, DIVIDER_COLOR, SIDEBAR_COLOR] {
                    check(name, fixed(logo), fixed(back), 3.0);
                }
            }
            for back in [DIVIDER_COLOR, CONTROL_HOVER] {
                check("low limit on a hover", t.warning, fixed(back), 4.5);
                check("critical limit on a hover", t.danger, fixed(back), 4.5);
            }
            check("check mark", t.primary_foreground, t.primary, 3.0);
            assert!(failures.is_empty(), "{failures:#?}");
        });
    }
}
