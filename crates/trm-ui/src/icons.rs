//! Icons embedded in the binary: the kit's default set plus the few others the app draws.
//!
//! `gpui_kit::assets::IconName` names every Lucide icon, but one that is neither in the default
//! set nor listed here has no image and draws nothing.

use std::borrow::Cow;

use gpui_kit::{
    AssetSource, Result, SharedString,
    assets::{Assets, icon_assets},
};

icon_assets!(
    ExtraIcons,
    [Circle, CircleDot, FileSymlink, Pencil, Plug, Trash, Unplug]
);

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
