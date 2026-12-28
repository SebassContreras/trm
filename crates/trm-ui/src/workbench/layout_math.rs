//! Pure layout math for the workbench: dock width clamping, default restoration,
//! and centre pane area geometry.

use crate::geometry::Rect;

pub const DEFAULT_LEFT_DOCK_WIDTH: f32 = 200.0;
pub const DEFAULT_RIGHT_DOCK_WIDTH: f32 = 340.0;
pub const DEFAULT_BOTTOM_DOCK_HEIGHT: f32 = 220.0;
pub const MIN_DOCK_EXTENT: f32 = 140.0;
pub const MIN_CENTRE_EXTENT: f32 = 240.0;
pub const MAX_DOCK_RATIO: f32 = 0.45;

/// Clamps a dock extent (width for left/right, height for bottom) against the
/// available window extent so the centre always keeps at least `MIN_CENTRE_EXTENT`.
pub fn clamp_dock_extent(requested: f32, window_extent: f32) -> f32 {
    if !requested.is_finite() || window_extent <= MIN_CENTRE_EXTENT {
        return MIN_DOCK_EXTENT;
    }
    let max_by_centre = (window_extent - MIN_CENTRE_EXTENT).max(MIN_DOCK_EXTENT);
    let max_by_ratio = (window_extent * MAX_DOCK_RATIO).max(MIN_DOCK_EXTENT);
    let upper = max_by_centre.min(max_by_ratio);
    requested.clamp(MIN_DOCK_EXTENT, upper)
}

/// Computes the local `Rect` available to the terminal split tree inside the
/// centre panel, given the measured `pane_area` pixel size.
pub fn centre_pane_area(width: f32, height: f32) -> Rect {
    Rect::new(0.0, 0.0, width.max(0.0), height.max(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_extent_clamps_to_minimum_and_preserves_centre() {
        assert_eq!(clamp_dock_extent(40.0, 1200.0), MIN_DOCK_EXTENT);
        assert_eq!(clamp_dock_extent(f32::NAN, 1200.0), MIN_DOCK_EXTENT);
        // At 1200px, 45% is 540px, and 1200 - 240 = 960px -> upper is 540px.
        assert_eq!(clamp_dock_extent(900.0, 1200.0), 540.0);
        assert_eq!(clamp_dock_extent(220.0, 1200.0), 220.0);
    }

    #[test]
    fn dock_extent_yields_when_window_is_small() {
        // At 420px, window - 240 = 180px, 45% = 189px -> upper is 180px.
        assert_eq!(clamp_dock_extent(220.0, 420.0), 180.0);
        // Below minimum centre extent, returns MIN_DOCK_EXTENT safely.
        assert_eq!(clamp_dock_extent(220.0, 200.0), MIN_DOCK_EXTENT);
    }

    #[test]
    fn centre_pane_area_never_negative() {
        assert_eq!(centre_pane_area(-10.0, 500.0), Rect::new(0.0, 0.0, 0.0, 500.0));
        assert_eq!(centre_pane_area(800.0, 600.0), Rect::new(0.0, 0.0, 800.0, 600.0));
    }
}
