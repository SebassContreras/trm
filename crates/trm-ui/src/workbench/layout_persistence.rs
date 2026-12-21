//! Serialization and validation of side-dock workbench layouts (`DockAreaState`).
//!
//! Only the side docks (`left_dock`, `right_dock`, `bottom_dock`) and `version` are
//! persisted; `center` is always replaced with the fixed `trm.centre` stub so
//! applying a layout never recreates or replaces the terminal centre.

use gpui_kit::component::dock::{DockAreaState, PanelState};

use super::catalogue::CENTRE_PANEL_NAME;

pub const WORKBENCH_LAYOUT_VERSION: usize = 1;

/// Serializes the side docks of `state`, stripping `center` to the fixed stub.
pub fn serialize_side_docks(state: &DockAreaState) -> Result<String, String> {
    let mut sanitized = state.clone();
    sanitized.version = Some(WORKBENCH_LAYOUT_VERSION);
    sanitized.center = PanelState::new(CENTRE_PANEL_NAME);
    serde_json::to_string(&sanitized).map_err(|e| format!("failed to serialize layout: {e}"))
}

/// Parses a saved side-dock layout JSON and validates its schema version.
pub fn parse_side_docks(json: &str) -> Result<DockAreaState, String> {
    let mut state: DockAreaState =
        serde_json::from_str(json).map_err(|e| format!("corrupt workbench layout: {e}"))?;
    if state.version != Some(WORKBENCH_LAYOUT_VERSION) {
        return Err(format!(
            "unsupported workbench layout version {:?} (expected {})",
            state.version, WORKBENCH_LAYOUT_VERSION
        ));
    }
    state.center = PanelState::new(CENTRE_PANEL_NAME);
    Ok(state)
}

#[cfg(test)]
mod tests {
    use gpui_kit::{component::dock::{DockPlacement, DockState}, px};

    use super::*;

    #[test]
    fn serialize_strips_center_and_roundtrips() {
        let state = DockAreaState {
            version: Some(99),
            center: PanelState::new("something.else"),
            left_dock: Some(DockState::new(
                PanelState::new("trm.projects"),
                DockPlacement::Left,
                px(220.0),
                true,
            )),
            right_dock: None,
            bottom_dock: None,
        };

        let json = match serialize_side_docks(&state) {
            Ok(json) => json,
            Err(err) => panic!("serialize failed: {err}"),
        };
        let parsed = match parse_side_docks(&json) {
            Ok(parsed) => parsed,
            Err(err) => panic!("parse failed: {err}"),
        };
        assert_eq!(parsed.version, Some(WORKBENCH_LAYOUT_VERSION));
        assert_eq!(parsed.center.panel_name, CENTRE_PANEL_NAME);
        assert!(parsed.left_dock.is_some());
    }

    #[test]
    fn parse_rejects_corrupt_json_and_wrong_version() {
        assert!(parse_side_docks("{bad").is_err());

        let wrong_ver = r#"{"version":42,"center":{"panel_name":"trm.centre","children":[],"info":{"panel":null}}}"#;
        assert!(parse_side_docks(wrong_ver).is_err());
    }
}
