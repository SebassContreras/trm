//! Block Elements (U+2580..=U+259F) drawn as rectangles instead of font glyphs.
//!
//! Font glyphs for `█`, `▀`, `▄`… rarely fill the whole cell: they stop short of the line box
//! and leave visible seams between rows and columns, which breaks the logos and box art that
//! agent CLIs print. Painting them as quads aligned to the cell grid makes them seamless.

/// Rectangles inside a cell, as `[x0, y0, x1, y1]` in eighths of the cell, plus the share of
/// the foreground colour (in percent) blended over the background.
#[derive(Debug, PartialEq, Eq)]
pub struct Block {
    pub rects: &'static [[u8; 4]],
    pub coverage: u8,
}

const FULL: &[[u8; 4]] = &[[0, 0, 8, 8]];

const fn solid(rects: &'static [[u8; 4]]) -> Block {
    Block {
        rects,
        coverage: 100,
    }
}

const fn shade(coverage: u8) -> Block {
    Block {
        rects: FULL,
        coverage,
    }
}

const UPPER_LEFT: [u8; 4] = [0, 0, 4, 4];
const UPPER_RIGHT: [u8; 4] = [4, 0, 8, 4];
const LOWER_LEFT: [u8; 4] = [0, 4, 4, 8];
const LOWER_RIGHT: [u8; 4] = [4, 4, 8, 8];

/// Rectangles inside a cell on a 16×16 grid (`[x0, y0, x1, y1]`) for Box Drawing (`U+2500..=U+257F`).
/// Painting box-drawing characters as cell-aligned rectangles prevents fallback-font column drift
/// and row/column hairline gaps in `claude`, `agy`, and TUI borders.
pub fn box_drawing(c: char) -> Option<&'static [[u8; 4]]> {
    let rects: &'static [[u8; 4]] = match c {
        // Light horizontal, vertical, corners, rounded corners, tees, cross
        '\u{2500}' => &[[0, 7, 16, 8]],
        '\u{2502}' => &[[7, 0, 8, 16]],
        '\u{250C}' | '\u{256D}' => &[[7, 7, 16, 8], [7, 8, 8, 16]],
        '\u{2510}' | '\u{256E}' => &[[0, 7, 8, 8], [7, 8, 8, 16]],
        '\u{2514}' | '\u{2570}' => &[[7, 0, 8, 8], [8, 7, 16, 8]],
        '\u{2518}' | '\u{256F}' => &[[7, 0, 8, 8], [0, 7, 7, 8]],
        '\u{251C}' => &[[7, 0, 8, 16], [8, 7, 16, 8]],
        '\u{2524}' => &[[7, 0, 8, 16], [0, 7, 7, 8]],
        '\u{252C}' => &[[0, 7, 16, 8], [7, 8, 8, 16]],
        '\u{2534}' => &[[0, 7, 16, 8], [7, 0, 8, 7]],
        '\u{253C}' => &[[0, 7, 16, 8], [7, 0, 8, 16]],
        // Heavy horizontal, vertical, corners, tees, cross
        '\u{2501}' => &[[0, 6, 16, 9]],
        '\u{2503}' => &[[6, 0, 9, 16]],
        '\u{250F}' => &[[6, 6, 16, 9], [6, 9, 9, 16]],
        '\u{2513}' => &[[0, 6, 9, 9], [6, 9, 9, 16]],
        '\u{2517}' => &[[6, 0, 9, 9], [9, 6, 16, 9]],
        '\u{251B}' => &[[6, 0, 9, 9], [0, 6, 6, 9]],
        '\u{2523}' => &[[6, 0, 9, 16], [9, 6, 16, 9]],
        '\u{252B}' => &[[6, 0, 9, 16], [0, 6, 6, 9]],
        '\u{2533}' => &[[0, 6, 16, 9], [6, 9, 9, 16]],
        '\u{253B}' => &[[0, 6, 16, 9], [6, 0, 9, 6]],
        '\u{254B}' => &[[0, 6, 16, 9], [6, 0, 9, 16]],
        // Double horizontal, vertical, corners, tees, cross
        '\u{2550}' => &[[0, 5, 16, 6], [0, 9, 16, 10]],
        '\u{2551}' => &[[5, 0, 6, 16], [9, 0, 10, 16]],
        '\u{2554}' => &[[5, 5, 16, 6], [9, 9, 16, 10], [5, 6, 6, 16], [9, 10, 10, 16]],
        '\u{2557}' => &[[0, 5, 10, 6], [0, 9, 6, 10], [9, 6, 10, 16], [5, 10, 6, 16]],
        '\u{255A}' => &[[5, 0, 6, 10], [9, 0, 10, 6], [6, 9, 16, 10], [10, 5, 16, 6]],
        '\u{255D}' => &[[5, 0, 6, 6], [9, 0, 10, 10], [0, 9, 9, 10], [0, 5, 5, 6]],
        '\u{2560}' => &[[5, 0, 6, 16], [9, 0, 10, 6], [9, 9, 10, 16], [10, 5, 16, 6], [10, 9, 16, 10]],
        '\u{2563}' => &[[9, 0, 10, 16], [5, 0, 6, 6], [5, 9, 6, 16], [0, 5, 5, 6], [0, 9, 5, 10]],
        '\u{2566}' => &[[0, 5, 16, 6], [0, 9, 6, 10], [9, 9, 16, 10], [5, 10, 6, 16], [9, 10, 10, 16]],
        '\u{2569}' => &[[0, 9, 16, 10], [0, 5, 6, 6], [9, 5, 16, 6], [5, 0, 6, 5], [9, 0, 10, 5]],
        '\u{256C}' => &[
            [0, 5, 6, 6],
            [9, 5, 16, 6],
            [0, 9, 6, 10],
            [9, 9, 16, 10],
            [5, 0, 6, 5],
            [5, 10, 6, 16],
            [9, 0, 10, 5],
            [9, 10, 10, 16],
        ],
        // Half-lines (light and heavy)
        '\u{2574}' => &[[0, 7, 8, 8]],
        '\u{2575}' => &[[7, 0, 8, 8]],
        '\u{2576}' => &[[7, 7, 16, 8]],
        '\u{2577}' => &[[7, 7, 8, 16]],
        '\u{2578}' => &[[0, 6, 9, 9]],
        '\u{2579}' => &[[6, 0, 9, 9]],
        '\u{257A}' => &[[6, 6, 16, 9]],
        '\u{257B}' => &[[6, 6, 9, 16]],
        _ => return None,
    };
    Some(rects)
}

/// The drawing of `c`, or `None` when it is not a block element.
pub fn block(c: char) -> Option<Block> {
    let block = match c {
        '\u{2580}' => solid(&[[0, 0, 8, 4]]),
        '\u{2581}' => solid(&[[0, 7, 8, 8]]),
        '\u{2582}' => solid(&[[0, 6, 8, 8]]),
        '\u{2583}' => solid(&[[0, 5, 8, 8]]),
        '\u{2584}' => solid(&[[0, 4, 8, 8]]),
        '\u{2585}' => solid(&[[0, 3, 8, 8]]),
        '\u{2586}' => solid(&[[0, 2, 8, 8]]),
        '\u{2587}' => solid(&[[0, 1, 8, 8]]),
        '\u{2588}' => solid(FULL),
        '\u{2589}' => solid(&[[0, 0, 7, 8]]),
        '\u{258A}' => solid(&[[0, 0, 6, 8]]),
        '\u{258B}' => solid(&[[0, 0, 5, 8]]),
        '\u{258C}' => solid(&[[0, 0, 4, 8]]),
        '\u{258D}' => solid(&[[0, 0, 3, 8]]),
        '\u{258E}' => solid(&[[0, 0, 2, 8]]),
        '\u{258F}' => solid(&[[0, 0, 1, 8]]),
        '\u{2590}' => solid(&[[4, 0, 8, 8]]),
        '\u{2591}' => shade(25),
        '\u{2592}' => shade(50),
        '\u{2593}' => shade(75),
        '\u{2594}' => solid(&[[0, 0, 8, 1]]),
        '\u{2595}' => solid(&[[7, 0, 8, 8]]),
        '\u{2596}' => solid(&[LOWER_LEFT]),
        '\u{2597}' => solid(&[LOWER_RIGHT]),
        '\u{2598}' => solid(&[UPPER_LEFT]),
        '\u{2599}' => solid(&[UPPER_LEFT, LOWER_LEFT, LOWER_RIGHT]),
        '\u{259A}' => solid(&[UPPER_LEFT, LOWER_RIGHT]),
        '\u{259B}' => solid(&[UPPER_LEFT, UPPER_RIGHT, LOWER_LEFT]),
        '\u{259C}' => solid(&[UPPER_LEFT, UPPER_RIGHT, LOWER_RIGHT]),
        '\u{259D}' => solid(&[UPPER_RIGHT]),
        '\u{259E}' => solid(&[UPPER_RIGHT, LOWER_LEFT]),
        '\u{259F}' => solid(&[UPPER_RIGHT, LOWER_LEFT, LOWER_RIGHT]),
        _ => return None,
    };
    Some(block)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rects(c: char) -> Vec<[u8; 4]> {
        block(c).map(|b| b.rects.to_vec()).unwrap_or_default()
    }

    #[test]
    fn exactly_the_block_elements_are_covered() {
        for code in 0x257Fu32..=0x25A0 {
            let Some(c) = char::from_u32(code) else {
                continue;
            };
            let expected = (0x2580..=0x259F).contains(&code);
            assert_eq!(block(c).is_some(), expected, "U+{code:04X}");
        }
        assert_eq!(block('a'), None);
        assert_eq!(block(' '), None);
    }

    #[test]
    fn halves_and_full_cell() {
        assert_eq!(rects('█'), vec![[0, 0, 8, 8]]);
        assert_eq!(rects('▀'), vec![[0, 0, 8, 4]]);
        assert_eq!(rects('▄'), vec![[0, 4, 8, 8]]);
        assert_eq!(rects('▌'), vec![[0, 0, 4, 8]]);
        assert_eq!(rects('▐'), vec![[4, 0, 8, 8]]);
    }

    #[test]
    fn partial_fills_grow_monotonically() {
        let lower: Vec<u8> = ('\u{2581}'..='\u{2588}')
            .map(|c| 8 - rects(c)[0][1])
            .collect();
        assert_eq!(lower, vec![1, 2, 3, 4, 5, 6, 7, 8]);
        let left: Vec<u8> = ('\u{2589}'..='\u{258F}').map(|c| rects(c)[0][2]).collect();
        assert_eq!(left, vec![7, 6, 5, 4, 3, 2, 1]);
    }

    #[test]
    fn quadrants_combine_corners() {
        assert_eq!(rects('▘'), vec![[0, 0, 4, 4]]);
        assert_eq!(rects('▛').len(), 3);
        assert_eq!(rects('▚').len(), 2);
        let quadrant_area = |c| -> u32 {
            rects(c)
                .iter()
                .map(|r| u32::from(r[2] - r[0]) * u32::from(r[3] - r[1]))
                .sum()
        };
        assert_eq!(quadrant_area('▟'), 48);
        assert_eq!(quadrant_area('▖'), 16);
    }

    #[test]
    fn shades_cover_the_whole_cell_partially() {
        let coverage: Vec<u8> = ['░', '▒', '▓']
            .iter()
            .map(|&c| block(c).map_or(0, |b| b.coverage))
            .collect();
        assert_eq!(coverage, vec![25, 50, 75]);
        assert_eq!(block('░').map(|b| b.rects.len()), Some(1));
        assert_eq!(block('█').map(|b| b.coverage), Some(100));
    }

    #[test]
    fn box_drawing_covers_rounded_light_heavy_and_double_borders() {
        for ch in ['─', '│', '╭', '╮', '╰', '╯', '━', '┃', '═', '║', '├', '┤', '┬', '┴', '┼'] {
            let rects = box_drawing(ch);
            assert!(rects.is_some(), "missing box drawing for {ch:?}");
            for &[x0, y0, x1, y1] in rects.unwrap_or_default() {
                assert!(x0 < x1 && x1 <= 16);
                assert!(y0 < y1 && y1 <= 16);
            }
        }
        assert_eq!(box_drawing('a'), None);
        assert_eq!(box_drawing('█'), None);
    }
}
