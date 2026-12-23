//! The app palette as a `gpui-component` theme, so dialogs, inputs and buttons match the panels.

use std::rc::Rc;

use gpui_kit::{
    App,
    component::{Theme, ThemeMode},
};

use crate::{
    BAR_COLOR, BORDER_COLOR, DIVIDER_COLOR, FOCUS_COLOR, PALETTE_COLOR, SIDEBAR_COLOR,
    TAB_ACTIVE_COLOR, TEXT_COLOR, TEXT_PRIMARY,
};

/// `FOCUS_COLOR`, darkened for pointer feedback.
const FOCUS_HOVER_COLOR: u32 = 0x2563eb;
const FOCUS_ACTIVE_COLOR: u32 = 0x1d4ed8;

/// Switches to the dark theme with the app's own surfaces, text and accent. Everything else
/// keeps the library's default.
pub fn install(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    let mut config = (*Theme::global(cx).dark_theme).clone();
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
        (&mut colors.input, BORDER_COLOR),
        (&mut colors.foreground, TEXT_PRIMARY),
        (&mut colors.popover_foreground, TEXT_PRIMARY),
        (&mut colors.secondary_foreground, TEXT_PRIMARY),
        (&mut colors.accent_foreground, TEXT_PRIMARY),
        (&mut colors.muted_foreground, TEXT_COLOR),
        (&mut colors.primary, FOCUS_COLOR),
        (&mut colors.primary_hover, FOCUS_HOVER_COLOR),
        (&mut colors.primary_active, FOCUS_ACTIVE_COLOR),
        (&mut colors.primary_foreground, 0xffffff),
        (&mut colors.ring, FOCUS_COLOR),
    ] {
        *slot = Some(format!("#{color:06x}").into());
    }
    Theme::update(cx, |theme| theme.apply_config(&Rc::new(config)));
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Hsla, TestAppContext, component::ActiveTheme as _, rgb};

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
            assert_eq!(theme.button_primary, color(FOCUS_COLOR));
        });
    }
}
