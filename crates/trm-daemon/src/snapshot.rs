//! Serializes a headless terminal into a self-contained VT byte stream.
//!
//! A client that resizes its emulator, feeds this stream and then applies the live output ends
//! up with the same screen, scrollback, cursor and input modes as the daemon's emulator. The
//! daemon never replays raw PTY bytes: those are truncated and cannot rebuild state.
//!
//! Known gaps: the scroll region, cursor style and tab stops are not serialized. Full-screen
//! programs set the first two again on every redraw.

use std::fmt::Write as _;

use alacritty_terminal::{
    event::EventListener,
    grid::Dimensions,
    index::{Column, Line},
    term::{
        Term, TermMode,
        cell::{Cell, Flags},
    },
    vte::ansi::{Color, NamedColor},
};

/// Terminal modes replayed as private mode set/reset sequences.
const PRIVATE_MODES: [(TermMode, u16); 11] = [
    (TermMode::APP_CURSOR, 1),
    (TermMode::ORIGIN, 6),
    (TermMode::LINE_WRAP, 7),
    (TermMode::MOUSE_REPORT_CLICK, 1000),
    (TermMode::MOUSE_DRAG, 1002),
    (TermMode::MOUSE_MOTION, 1003),
    (TermMode::FOCUS_IN_OUT, 1004),
    (TermMode::UTF8_MOUSE, 1005),
    (TermMode::SGR_MOUSE, 1006),
    (TermMode::ALTERNATE_SCROLL, 1007),
    (TermMode::BRACKETED_PASTE, 2004),
];

/// Captures `term` as a VT stream no larger than `max_len` bytes. When the stream would be
/// larger, the oldest scrollback lines are dropped; the visible screen is always kept.
///
/// While the alternate screen is active the primary screen is inspected by swapping to it.
/// Swapping back clears the alternate screen, so its grid is put back from a copy and `term`
/// ends up as it started.
pub fn capture<L: EventListener>(term: &mut Term<L>, max_len: usize) -> Vec<u8> {
    let alt_screen = term.mode().contains(TermMode::ALT_SCREEN);
    let mut out = String::from("\x1bc");

    if alt_screen {
        let alt_body = body(term, 0);
        let alt_grid = term.grid().clone();
        term.swap_alt();
        let budget = max_len.saturating_sub(alt_body.len() + 1024);
        out.push_str(&fit_body(term, budget));
        term.swap_alt();
        *term.grid_mut() = alt_grid;
        out.push_str("\x1b[?1049h");
        out.push_str(&alt_body);
    } else {
        out.push_str(&fit_body(term, max_len.saturating_sub(1024)));
    }

    modes(term, &mut out);
    out.into_bytes()
}

/// The largest scrollback that fits `budget`, found by halving.
fn fit_body<L: EventListener>(term: &Term<L>, budget: usize) -> String {
    let mut history = term.grid().history_size();
    loop {
        let text = body(term, history);
        if text.len() <= budget || history == 0 {
            return text;
        }
        history /= 2;
    }
}

/// `history` scrollback lines followed by the screen, then the cursor position. Rows are
/// separated by CR LF so the lines above the screen scroll into the client's scrollback.
fn body<L: EventListener>(term: &Term<L>, history: usize) -> String {
    let grid = term.grid();
    let columns = grid.columns();
    let screen_lines = grid.screen_lines();
    let first = -i32::try_from(history.min(grid.history_size())).unwrap_or(0);
    let last = i32::try_from(screen_lines).unwrap_or(i32::MAX);

    let mut out = String::from("\x1b[0m\x1b[H\x1b[2J");
    let mut pen = Pen::default();
    for line in first..last {
        if line != first {
            out.push_str("\r\n");
        }
        let row = &grid[Line(line)];
        let used = (0..columns)
            .rev()
            .find(|&c| !is_blank(&row[Column(c)]))
            .map_or(0, |c| c + 1);
        for column in 0..used {
            let cell = &row[Column(column)];
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            pen.apply(cell, &mut out);
            out.push(cell.c);
            for extra in cell.zerowidth().unwrap_or(&[]) {
                out.push(*extra);
            }
        }
        if pen != Pen::default() {
            out.push_str("\x1b[0m");
            pen = Pen::default();
        }
    }

    let cursor = grid.cursor.point;
    let _ = write!(
        out,
        "\x1b[{};{}H",
        usize::try_from(cursor.line.0).unwrap_or(0) + 1,
        cursor.column.0 + 1
    );
    out
}

fn modes<L: EventListener>(term: &Term<L>, out: &mut String) {
    let mode = term.mode();
    for (flag, code) in PRIVATE_MODES {
        let _ = write!(
            out,
            "\x1b[?{code}{}",
            if mode.contains(flag) { 'h' } else { 'l' }
        );
    }
    out.push_str(if mode.contains(TermMode::APP_KEYPAD) {
        "\x1b="
    } else {
        "\x1b>"
    });
    out.push_str(if mode.contains(TermMode::SHOW_CURSOR) {
        "\x1b[?25h"
    } else {
        "\x1b[?25l"
    });
    let kitty_bits = kitty_keyboard_bits(*mode);
    if kitty_bits != 0 {
        let _ = write!(out, "\x1b[>{kitty_bits}u");
    }
}

fn kitty_keyboard_bits(mode: TermMode) -> u8 {
    let mut bits = 0u8;
    if mode.contains(TermMode::DISAMBIGUATE_ESC_CODES) {
        bits |= 1 << 0;
    }
    if mode.contains(TermMode::REPORT_EVENT_TYPES) {
        bits |= 1 << 1;
    }
    if mode.contains(TermMode::REPORT_ALTERNATE_KEYS) {
        bits |= 1 << 2;
    }
    if mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC) {
        bits |= 1 << 3;
    }
    if mode.contains(TermMode::REPORT_ASSOCIATED_TEXT) {
        bits |= 1 << 4;
    }
    bits
}

/// A cell that prints nothing and changes nothing: trailing ones need not be sent.
fn is_blank(cell: &Cell) -> bool {
    cell.c == ' '
        && cell.bg == Color::Named(NamedColor::Background)
        && !cell
            .flags
            .intersects(Flags::INVERSE | Flags::ALL_UNDERLINES | Flags::STRIKEOUT | Flags::HIDDEN)
        && cell.zerowidth().is_none()
}

/// The SGR state last written to the output, so only changes are re-sent.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Pen {
    fg: Color,
    bg: Color,
    flags: Flags,
}

impl Default for Pen {
    fn default() -> Self {
        Self {
            fg: Color::Named(NamedColor::Foreground),
            bg: Color::Named(NamedColor::Background),
            flags: Flags::empty(),
        }
    }
}

const SGR_FLAGS: [(Flags, &str); 9] = [
    (Flags::BOLD, "1"),
    (Flags::DIM, "2"),
    (Flags::ITALIC, "3"),
    (Flags::UNDERLINE, "4"),
    (Flags::INVERSE, "7"),
    (Flags::HIDDEN, "8"),
    (Flags::STRIKEOUT, "9"),
    (Flags::DOUBLE_UNDERLINE, "21"),
    (Flags::UNDERCURL, "4:3"),
];

impl Pen {
    fn apply(&mut self, cell: &Cell, out: &mut String) {
        let wanted = Pen {
            fg: cell.fg,
            bg: cell.bg,
            flags: cell.flags
                & (Flags::BOLD
                    | Flags::DIM
                    | Flags::ITALIC
                    | Flags::INVERSE
                    | Flags::HIDDEN
                    | Flags::STRIKEOUT
                    | Flags::ALL_UNDERLINES),
        };
        if *self == wanted {
            return;
        }
        out.push_str("\x1b[0");
        for (flag, code) in SGR_FLAGS {
            if wanted.flags.contains(flag) {
                out.push(';');
                out.push_str(code);
            }
        }
        color(wanted.fg, true, out);
        color(wanted.bg, false, out);
        out.push('m');
        *self = wanted;
    }
}

/// Appends the SGR parameters for `color`; the default colors are covered by the leading reset.
fn color(color: Color, foreground: bool, out: &mut String) {
    let (base, bright_base, extended) = if foreground {
        (30, 90, 38)
    } else {
        (40, 100, 48)
    };
    let _ = match color {
        Color::Named(name) => match name as usize {
            n @ 0..=7 => write!(out, ";{}", base + n),
            n @ 8..=15 => write!(out, ";{}", bright_base + n - 8),
            _ => Ok(()),
        },
        Color::Indexed(index) => write!(out, ";{extended};5;{index}"),
        Color::Spec(rgb) => write!(out, ";{extended};2;{};{};{}", rgb.r, rgb.g, rgb.b),
    };
}

#[cfg(test)]
mod tests {
    use alacritty_terminal::{event::VoidListener, term::Config, vte::ansi::Processor};

    use super::*;

    struct Size(usize, usize);

    impl Dimensions for Size {
        fn total_lines(&self) -> usize {
            self.1
        }
        fn screen_lines(&self) -> usize {
            self.1
        }
        fn columns(&self) -> usize {
            self.0
        }
    }

    fn filled_term(lines: usize) -> (Term<VoidListener>, Processor) {
        let mut term = Term::new(Config::default(), &Size(40, 5), VoidListener);
        let mut processor = Processor::default();
        for n in 0..lines {
            processor.advance(&mut term, format!("line-{n}\r\n").as_bytes());
        }
        processor.advance(&mut term, b"screen-end");
        (term, processor)
    }

    fn text_of(term: &Term<VoidListener>) -> Vec<String> {
        let grid = term.grid();
        let first = -i32::try_from(grid.history_size()).unwrap_or(0);
        (first..5)
            .map(|line| {
                (0..40)
                    .map(|c| grid[Line(line)][Column(c)].c)
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    #[test]
    fn an_oversized_snapshot_drops_old_scrollback_but_keeps_the_screen() {
        let (mut term, _) = filled_term(5_000);
        let full = capture(&mut term, usize::MAX);
        let limit = full.len() / 4;
        let small = capture(&mut term, limit);
        assert!(small.len() <= limit, "{} > {limit}", small.len());

        let mut copy = Term::new(Config::default(), &Size(40, 5), VoidListener);
        Processor::<alacritty_terminal::vte::ansi::StdSyncHandler>::default()
            .advance(&mut copy, &small);
        let (live, rebuilt) = (text_of(&term), text_of(&copy));
        assert!(
            rebuilt.len() < live.len(),
            "scrollback should have been cut"
        );
        assert_eq!(rebuilt[rebuilt.len() - 5..], live[live.len() - 5..]);
        assert!(rebuilt.iter().any(|l| l == "screen-end"));
    }

    #[test]
    fn capturing_leaves_the_alternate_screen_term_unchanged() {
        let (mut term, mut processor) = filled_term(20);
        processor.advance(&mut term, b"\x1b[?1049h\x1b[2J\x1b[2;3Halt-text");
        let before = text_of(&term);
        let cursor = term.grid().cursor.point;
        let _ = capture(&mut term, usize::MAX);
        assert!(term.mode().contains(TermMode::ALT_SCREEN));
        assert_eq!(text_of(&term), before);
        assert_eq!(term.grid().cursor.point, cursor);
    }

    #[test]
    fn capturing_is_invisible_to_a_full_screen_program() {
        // A fixed footer (scroll region), a colour in use and an escape sequence cut in half.
        let start = b"\x1b[?1049h\x1b[2J\x1b[1;1Hone\r\ntwo\r\nthree\r\nfour\r\nfooter\
            \x1b[1;4r\x1b[2;1H\x1b[31mred\x1b[3";
        let rest = b";1Hstill-red";
        let (mut watched, mut processor) = filled_term(20);
        let (mut untouched, mut other) = filled_term(20);
        processor.advance(&mut watched, start);
        other.advance(&mut untouched, start);
        let _ = capture(&mut watched, usize::MAX);
        let _ = capture(&mut watched, usize::MAX);
        assert_eq!(text_of(&watched), text_of(&untouched));
        processor.advance(&mut watched, rest);
        other.advance(&mut untouched, rest);
        assert_eq!(text_of(&watched), text_of(&untouched));
        let cell = |term: &Term<VoidListener>| term.grid()[Line(2)][Column(0)].clone();
        assert_eq!(cell(&watched), cell(&untouched));
        // The primary screen comes back intact as well.
        for (term, parser) in [(&mut watched, &mut processor), (&mut untouched, &mut other)] {
            parser.advance(term, b"\x1b[?1049l");
        }
        assert_eq!(text_of(&watched), text_of(&untouched));
    }

    #[test]
    fn capturing_preserves_kitty_keyboard_mode() {
        let config = Config {
            kitty_keyboard: true,
            ..Config::default()
        };
        let mut term = Term::new(config.clone(), &Size(40, 5), VoidListener);
        let mut processor: Processor = Processor::default();
        processor.advance(&mut term, b"\x1b[>5u");
        assert!(term.mode().contains(TermMode::DISAMBIGUATE_ESC_CODES));
        assert!(term.mode().contains(TermMode::REPORT_ALTERNATE_KEYS));

        let data = capture(&mut term, usize::MAX);
        let mut copy = Term::new(config, &Size(40, 5), VoidListener);
        Processor::<alacritty_terminal::vte::ansi::StdSyncHandler>::default()
            .advance(&mut copy, &data);
        assert!(copy.mode().contains(TermMode::DISAMBIGUATE_ESC_CODES));
        assert!(copy.mode().contains(TermMode::REPORT_ALTERNATE_KEYS));
        assert!(!copy.mode().contains(TermMode::REPORT_EVENT_TYPES));
    }
}
