//! Pure layout math for the split tree: where every pane and divider goes in a rectangle,
//! how a drag changes a split ratio, and which pane is next to another one.
//! Knows nothing about GPUI, so it is covered by plain unit tests.

use trm_proto::{Layout, SessionId, SplitAxis};

/// Thickness of the draggable gap between two panes, in logical pixels.
pub const DIVIDER: f32 = 4.0;

/// A split never gives either side less than this share (thousandths).
const MIN_RATIO: f32 = 50.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    fn center(&self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
}

/// Where a split sits in the tree: `false` is the first child, `true` the second.
pub type Path = Vec<bool>;

#[derive(Debug, Clone, PartialEq)]
pub struct PanePlace {
    pub id: SessionId,
    pub rect: Rect,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DividerPlace {
    pub path: Path,
    pub axis: SplitAxis,
    pub rect: Rect,
    /// The rectangle of the whole split, which a drag measures the new ratio against.
    pub parent: Rect,
}

/// Lays `layout` out inside `area`.
pub fn place(layout: &Layout, area: Rect) -> (Vec<PanePlace>, Vec<DividerPlace>) {
    let mut panes = Vec::new();
    let mut dividers = Vec::new();
    walk(layout, area, &mut Vec::new(), &mut panes, &mut dividers);
    (panes, dividers)
}

fn walk(
    layout: &Layout,
    area: Rect,
    path: &mut Path,
    panes: &mut Vec<PanePlace>,
    dividers: &mut Vec<DividerPlace>,
) {
    match layout {
        Layout::Pane(id) => panes.push(PanePlace {
            id: *id,
            rect: area,
        }),
        Layout::Split {
            axis,
            ratio,
            first,
            second,
        } => {
            let share = f32::from(*ratio) / 1000.0;
            let (a, gap, b) = match axis {
                SplitAxis::Horizontal => {
                    let first_w = ((area.w - DIVIDER).max(0.0) * share).floor();
                    (
                        Rect::new(area.x, area.y, first_w, area.h),
                        Rect::new(area.x + first_w, area.y, DIVIDER, area.h),
                        Rect::new(
                            area.x + first_w + DIVIDER,
                            area.y,
                            (area.w - first_w - DIVIDER).max(0.0),
                            area.h,
                        ),
                    )
                }
                SplitAxis::Vertical => {
                    let first_h = ((area.h - DIVIDER).max(0.0) * share).floor();
                    (
                        Rect::new(area.x, area.y, area.w, first_h),
                        Rect::new(area.x, area.y + first_h, area.w, DIVIDER),
                        Rect::new(
                            area.x,
                            area.y + first_h + DIVIDER,
                            area.w,
                            (area.h - first_h - DIVIDER).max(0.0),
                        ),
                    )
                }
            };
            dividers.push(DividerPlace {
                path: path.clone(),
                axis: *axis,
                rect: gap,
                parent: area,
            });
            path.push(false);
            walk(first, a, path, panes, dividers);
            path.pop();
            path.push(true);
            walk(second, b, path, panes, dividers);
            path.pop();
        }
    }
}

/// The ratio (thousandths) that puts the divider under `pointer`, kept within sane bounds.
pub fn ratio_for(divider: &DividerPlace, pointer: (f32, f32)) -> u16 {
    let (offset, span) = match divider.axis {
        SplitAxis::Horizontal => (pointer.0 - divider.parent.x, divider.parent.w),
        SplitAxis::Vertical => (pointer.1 - divider.parent.y, divider.parent.h),
    };
    let usable = (span - DIVIDER).max(1.0);
    let ratio = ((offset - DIVIDER / 2.0) / usable * 1000.0).clamp(MIN_RATIO, 1000.0 - MIN_RATIO);
    // Clamped to 50..=950 above, so the conversion cannot lose anything.
    ratio.round() as u16
}

/// A copy of `layout` with the split at `path` set to `ratio`. A path that does not lead to
/// a split leaves the layout as it was.
pub fn with_ratio(layout: &Layout, path: &[bool], ratio: u16) -> Layout {
    match (layout, path.split_first()) {
        (
            Layout::Split {
                axis,
                first,
                second,
                ..
            },
            None,
        ) => Layout::Split {
            axis: *axis,
            ratio,
            first: first.clone(),
            second: second.clone(),
        },
        (
            Layout::Split {
                axis,
                ratio: current,
                first,
                second,
            },
            Some((&side, rest)),
        ) => {
            let (first, second) = if side {
                (first.clone(), Box::new(with_ratio(second, rest, ratio)))
            } else {
                (Box::new(with_ratio(first, rest, ratio)), second.clone())
            };
            Layout::Split {
                axis: *axis,
                ratio: *current,
                first,
                second,
            }
        }
        (leaf, _) => leaf.clone(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

/// The pane next to `from` in `direction`: the closest one that lies entirely beyond its
/// edge, preferring the one most aligned with it.
pub fn neighbor(panes: &[PanePlace], from: SessionId, direction: Direction) -> Option<SessionId> {
    let origin = panes.iter().find(|p| p.id == from)?.rect;
    let (ox, oy) = origin.center();
    panes
        .iter()
        .filter(|p| p.id != from)
        .filter_map(|p| {
            let r = p.rect;
            let (gap, across) = match direction {
                Direction::Left => (origin.x - (r.x + r.w), (r.center().1 - oy).abs()),
                Direction::Right => (r.x - (origin.x + origin.w), (r.center().1 - oy).abs()),
                Direction::Up => (origin.y - (r.y + r.h), (r.center().0 - ox).abs()),
                Direction::Down => (r.y - (origin.y + origin.h), (r.center().0 - ox).abs()),
            };
            (gap >= -0.5).then_some((p.id, gap, across))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.2.total_cmp(&b.2)))
        .map(|(id, ..)| id)
}

/// A place in a pane's grid of characters, as pointed at with the mouse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridSpot {
    pub col: usize,
    pub row: usize,
    /// The pointer is over the right half of the character.
    pub right_half: bool,
}

/// The spot under `pointer`, which is relative to the first character. Outside the grid it is
/// the nearest one, so a drag may leave the pane.
pub fn grid_spot(pointer: (f32, f32), cell: (f32, f32), cols: u16, rows: u16) -> GridSpot {
    let last_col = f32::from(cols.saturating_sub(1));
    let last_row = f32::from(rows.saturating_sub(1));
    let x = pointer.0 / cell.0;
    GridSpot {
        col: x.floor().clamp(0.0, last_col) as usize,
        row: (pointer.1 / cell.1).floor().clamp(0.0, last_row) as usize,
        right_half: x >= last_col + 1.0 || (x >= 0.0 && x.fract() >= 0.5),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_pointer_is_mapped_to_the_nearest_character() {
        let at = |x, y| {
            let spot = grid_spot((x, y), (10.0, 20.0), 80, 24);
            (spot.col, spot.row, spot.right_half)
        };
        assert_eq!(at(0.0, 0.0), (0, 0, false));
        assert_eq!(at(26.0, 45.0), (2, 2, true));
        assert_eq!(at(-30.0, -5.0), (0, 0, false), "left of and above the pane");
        assert_eq!(at(9000.0, 9000.0), (79, 23, true), "beyond the last one");
    }

    use super::*;

    fn pane(id: u64) -> Layout {
        Layout::Pane(SessionId(id))
    }

    fn split(axis: SplitAxis, ratio: u16, first: Layout, second: Layout) -> Layout {
        Layout::Split {
            axis,
            ratio,
            first: Box::new(first),
            second: Box::new(second),
        }
    }

    const AREA: Rect = Rect {
        x: 0.0,
        y: 0.0,
        w: 1004.0,
        h: 504.0,
    };

    #[test]
    fn panes_and_dividers_tile_the_area_without_gaps_or_overlap() {
        let layout = split(
            SplitAxis::Horizontal,
            500,
            pane(1),
            split(SplitAxis::Vertical, 500, pane(2), pane(3)),
        );
        let (panes, dividers) = place(&layout, AREA);
        assert_eq!(panes.len(), 3);
        assert_eq!(dividers.len(), 2);
        assert_eq!(panes[0].rect, Rect::new(0.0, 0.0, 500.0, 504.0));
        assert_eq!(dividers[0].rect, Rect::new(500.0, 0.0, DIVIDER, 504.0));
        assert_eq!(panes[1].rect, Rect::new(504.0, 0.0, 500.0, 250.0));
        assert_eq!(panes[2].rect, Rect::new(504.0, 254.0, 500.0, 250.0));
        assert_eq!(dividers[1].path, vec![true]);
    }

    #[test]
    fn dragging_a_divider_gives_a_clamped_ratio() {
        let layout = split(SplitAxis::Horizontal, 500, pane(1), pane(2));
        let (_, dividers) = place(&layout, AREA);
        let divider = &dividers[0];
        assert_eq!(ratio_for(divider, (252.0, 10.0)), 250);
        assert_eq!(
            ratio_for(divider, (-50.0, 0.0)),
            50,
            "never fully collapses"
        );
        assert_eq!(ratio_for(divider, (5000.0, 0.0)), 950);

        let dragged = with_ratio(&layout, &[], 300);
        assert_eq!(dragged, split(SplitAxis::Horizontal, 300, pane(1), pane(2)));
    }

    #[test]
    fn with_ratio_edits_only_the_addressed_split() {
        let layout = split(
            SplitAxis::Horizontal,
            500,
            pane(1),
            split(SplitAxis::Vertical, 500, pane(2), pane(3)),
        );
        let edited = with_ratio(&layout, &[true], 800);
        assert_eq!(
            edited,
            split(
                SplitAxis::Horizontal,
                500,
                pane(1),
                split(SplitAxis::Vertical, 800, pane(2), pane(3))
            )
        );
        assert_eq!(
            with_ratio(&layout, &[false, true], 1),
            layout,
            "a bad path is a no-op"
        );
    }

    #[test]
    fn focus_moves_to_the_adjacent_pane() {
        let layout = split(
            SplitAxis::Horizontal,
            500,
            pane(1),
            split(SplitAxis::Vertical, 500, pane(2), pane(3)),
        );
        let (panes, _) = place(&layout, AREA);
        let go = |from, dir| neighbor(&panes, SessionId(from), dir).map(|id| id.0);
        assert_eq!(
            go(1, Direction::Right),
            Some(2),
            "the closer-aligned of 2 and 3"
        );
        assert_eq!(go(2, Direction::Down), Some(3));
        assert_eq!(go(3, Direction::Up), Some(2));
        assert_eq!(go(3, Direction::Left), Some(1));
        assert_eq!(go(1, Direction::Left), None);
        assert_eq!(go(2, Direction::Up), None);
    }
}
