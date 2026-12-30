//! Icons embedded in the binary: the kit's default set plus the few others the app draws.
//!
//! `gpui_kit::assets::IconName` names every Lucide icon, but one that is neither in the default
//! set nor listed here has no image and draws nothing.

use std::borrow::Cow;

use gpui_kit::{
    AssetSource, Result, SharedString,
    assets::{Assets, icon_assets},
    component::Icon,
    prelude::Styled as _,
    rgb,
};
use trm_proto::AgentKind;

use crate::theme;

icon_assets!(
    ExtraIcons,
    [
        Circle,
        CircleDot,
        FileSymlink,
        Hourglass,
        Pencil,
        Plug,
        Trash,
        Unplug
    ]
);

/// The logo of an agent, in its own color. The files are the official ones, unchanged: "Claude
/// Spark" from <https://www.anthropic.com/press-kit>, the white Antigravity symbol from
/// <https://antigravity.google/press> and the transparent logo for dark backgrounds from
/// <https://opencode.ai/brand>, only centred on a square canvas because a taller one is cut. They
/// are trademarks: do not redraw them. Only `controls::agent_state_logo` gives them another
/// color, to show a state.
pub fn agent_logo(agent: AgentKind) -> Icon {
    let (svg, color): (&[u8], u32) = match agent {
        AgentKind::Claude => (
            include_bytes!("../assets/brands/claude.svg"),
            theme::CLAUDE_LOGO,
        ),
        AgentKind::Agy => (
            include_bytes!("../assets/brands/antigravity.svg"),
            theme::ANTIGRAVITY_LOGO,
        ),
        AgentKind::Opencode => (
            include_bytes!("../assets/brands/opencode.svg"),
            theme::OPENCODE_LOGO,
        ),
    };
    Icon::default().data(svg).text_color(rgb(color))
}

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match ExtraIcons.load(path)? {
            Some(bytes) => Ok(Some(bytes)),
            None => Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        Ok(paths)
    }
}
