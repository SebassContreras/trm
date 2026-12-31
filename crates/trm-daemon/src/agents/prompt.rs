//! Safe prompt formatting and live input-box draft detection for coding agents (`claude`, `agy`).
//!
//! Operates directly on the daemon's headless `alacritty_terminal` grid so cell attributes
//! (`Flags::DIM`, muted RGB placeholder foregrounds) and cursor position distinguish real
//! half-typed user drafts from idle placeholder hints.

use alacritty_terminal::{
    grid::{Dimensions as _, Grid},
    index::{Column, Line},
    term::{
        Term,
        cell::{Cell, Flags},
    },
    vte::ansi::{Color, Rgb},
};
use trm_proto::{MAX_PTY_CHUNK, ProtocolError};

const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

/// Maximum preview characters returned in [`ProtocolError::DraftDetected`].
const MAX_DRAFT_PREVIEW_CHARS: usize = 120;

/// Extracts a trimmed single screen row from an `alacritty_terminal` grid.
pub fn grid_row_text(grid: &Grid<Cell>, row: i32, cols: usize) -> String {
    let r = &grid[Line(row)];
    let text: String = (0..cols).map(|c| r[Column(c)].c).collect();
    text.trim_end().to_owned()
}

/// Formats `text` into a single atomic PTY payload (body + trailing `\r`) for safe submission.
///
/// - Rejects oversized inputs before allocating (`MAX_PTY_CHUNK`).
/// - Strips embedded bracketed-paste markers (`\x1b[200~` / `\x1b[201~`) in a single linear pass
///   so nested markers cannot cause quadratic work or escape bracketed paste.
/// - Rejects unexpected C0/C1 control characters (only `\r`, `\n`, and `\t` are permitted).
/// - Rejects empty/whitespace-only prompts after sanitization.
/// - Refuses multi-line prompts when `bracketed_paste` is disabled, so line breaks cannot execute
///   as separate shell commands.
/// - Wraps the sanitized text in `\x1b[200~...\x1b[201~` when `bracketed_paste` is enabled and
///   appends `\r` so body and Enter travel in one atomic PTY write.
pub fn format_prompt(text: &str, bracketed_paste: bool) -> Result<Vec<u8>, ProtocolError> {
    if text.len() > MAX_PTY_CHUNK {
        return Err(ProtocolError::PayloadTooLarge {
            len: text.len() as u64,
        });
    }

    let clean_bytes = strip_paste_markers_linear(text.as_bytes());
    let clean = std::str::from_utf8(&clean_bytes).map_err(|_| ProtocolError::InvalidCommand {
        reason: "prompt is not valid UTF-8".to_owned(),
    })?;

    if clean
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
    {
        return Err(ProtocolError::InvalidCommand {
            reason: "prompt cannot contain control characters".to_owned(),
        });
    }

    let normalized = clean.replace("\r\n", "\r").replace('\n', "\r");
    if normalized.trim().is_empty() {
        return Err(ProtocolError::InvalidCommand {
            reason: "prompt must be non-empty".to_owned(),
        });
    }

    if !bracketed_paste && normalized.contains('\r') {
        return Err(ProtocolError::InvalidCommand {
            reason: "multi-line prompts require the terminal application to enable bracketed paste"
                .to_owned(),
        });
    }

    let extra = if bracketed_paste {
        PASTE_START.len() + PASTE_END.len() + 1
    } else {
        1
    };
    let total_len = normalized.len() + extra;
    if total_len > MAX_PTY_CHUNK {
        return Err(ProtocolError::PayloadTooLarge {
            len: total_len as u64,
        });
    }

    let mut payload = Vec::with_capacity(total_len);
    if bracketed_paste {
        payload.extend_from_slice(PASTE_START);
        payload.extend_from_slice(normalized.as_bytes());
        payload.extend_from_slice(PASTE_END);
    } else {
        payload.extend_from_slice(normalized.as_bytes());
    }
    payload.push(b'\r');
    Ok(payload)
}

/// Removes every occurrence of `PASTE_START` and `PASTE_END` (including nested markers formed by
/// removing an inner marker) in strict O(N) time and space.
fn strip_paste_markers_linear(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    for &b in input {
        out.push(b);
        if out.ends_with(PASTE_END) {
            out.truncate(out.len() - PASTE_END.len());
        } else if out.ends_with(PASTE_START) {
            out.truncate(out.len() - PASTE_START.len());
        }
    }
    out
}

/// Detects whether an agent's input box currently contains a half-typed user draft.
///
/// Returns `Some(preview)` when non-placeholder text is found inside the bottom `────` input box
/// of `claude` (`❯`) or `agy` (`>`), and `None` when the input box is absent, empty, or only
/// displays an idle placeholder hint.
pub fn detect_draft<T>(term: &Term<T>) -> Option<String> {
    let cols = term.columns();
    let rows = term.screen_lines();
    if cols == 0 || rows < 3 {
        return None;
    }

    let grid = term.grid();
    let bottom_rule = (0..rows).rev().find(|&r| {
        i32::try_from(r)
            .ok()
            .is_some_and(|line| is_horizontal_rule(&grid_row_text(grid, line, cols)))
    })?;
    let top_rule = (0..bottom_rule).rev().find(|&r| {
        i32::try_from(r)
            .ok()
            .is_some_and(|line| is_horizontal_rule(&grid_row_text(grid, line, cols)))
    })?;

    let first_row = top_rule + 1;
    if first_row >= bottom_rule {
        return None;
    }

    let first_line = &grid[Line(i32::try_from(first_row).ok()?)];
    let prompt_col = (0..cols).find(|&c| !is_blank_cell(first_line[Column(c)].c))?;
    if !matches!(first_line[Column(prompt_col)].c, '❯' | '>') {
        return None;
    }

    let mut content_start = prompt_col + 1;
    if content_start < cols && is_blank_cell(first_line[Column(content_start)].c) {
        content_start += 1;
    }

    let single_line_box = bottom_rule == first_row + 1;
    let cursor = grid.cursor.point;
    let cursor_past_start =
        cursor.line.0 == i32::try_from(first_row).ok()? && cursor.column.0 > content_start;

    let mut draft_lines = Vec::new();
    for r in first_row..bottom_rule {
        let row = &grid[Line(i32::try_from(r).ok()?)];
        let start_col = if r == first_row { content_start } else { 0 };
        let Some(last_col) = (start_col..cols)
            .rev()
            .find(|&c| !is_blank_cell(row[Column(c)].c))
        else {
            continue;
        };

        if r == first_row && single_line_box && !cursor_past_start {
            let all_dim = (start_col..=last_col)
                .filter(|&c| !is_blank_cell(row[Column(c)].c))
                .all(|c| row[Column(c)].flags.contains(Flags::DIM));
            let all_muted_rgb_hint = (start_col..=last_col)
                .filter(|&c| !is_blank_cell(row[Column(c)].c))
                .all(|c| matches!(row[Column(c)].fg, Color::Spec(rgb) if is_muted_hint_rgb(rgb)));
            if all_dim || all_muted_rgb_hint {
                continue;
            }
        }

        let line_str: String = (start_col..=last_col)
            .map(|c| row[Column(c)].c)
            .collect();
        let trimmed = line_str.trim();
        if !trimmed.is_empty() {
            draft_lines.push(trimmed.to_owned());
        }
    }

    if draft_lines.is_empty() {
        return None;
    }

    let joined = draft_lines.join("\n");
    Some(truncate_preview(&joined, MAX_DRAFT_PREVIEW_CHARS))
}

/// Returns whether an explicit RGB foreground looks like a muted placeholder hint (e.g. `agy`'s
/// `Rgb(126, 134, 173)`), rather than bright text or a saturated syntax-highlighted token.
fn is_muted_hint_rgb(rgb: Rgb) -> bool {
    let max = rgb.r.max(rgb.g).max(rgb.b);
    let min = rgb.r.min(rgb.g).min(rgb.b);
    let chroma = max - min;
    let avg = (u16::from(rgb.r) + u16::from(rgb.g) + u16::from(rgb.b)) / 3;
    chroma <= 64 && (70..=180).contains(&avg)
}

fn is_blank_cell(c: char) -> bool {
    c == ' ' || c == '\u{00a0}' || c == '\0'
}

fn is_horizontal_rule(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.chars().count() >= 8 && trimmed.chars().all(|c| matches!(c, '─' | '━'))
}

fn truncate_preview(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

#[cfg(test)]
mod tests {
    use alacritty_terminal::{
        event::VoidListener,
        term::{Config, Term, test::TermSize},
        vte::ansi::Processor,
    };

    use super::*;

    fn term_with(ansi: &str) -> Term<VoidListener> {
        let mut term = Term::new(Config::default(), &TermSize::new(100, 12), VoidListener);
        let mut processor: Processor = Processor::default();
        processor.advance(&mut term, ansi.as_bytes());
        term
    }

    #[test]
    fn format_prompt_wraps_bracketed_paste_and_strips_nested_markers_linearly()
    -> Result<(), ProtocolError> {
        let payload = format_prompt("line 1\r\nline 2\nline 3", true)?;
        assert_eq!(payload, b"\x1b[200~line 1\rline 2\rline 3\x1b[201~\r");

        let nested = format_prompt("a\x1b[2\x1b[201~01~b\x1b[200~c", true)?;
        assert_eq!(nested, b"\x1b[200~abc\x1b[201~\r");

        // Single-line works without bracketed paste; multi-line without bracketed paste is refused.
        assert_eq!(format_prompt("hello", false)?, b"hello\r");
        assert!(matches!(
            format_prompt("hello\nworld", false),
            Err(ProtocolError::InvalidCommand { .. })
        ));

        // Prompt containing only paste markers or whitespace is refused after stripping.
        assert!(matches!(
            format_prompt("\x1b[200~\x1b[201~   ", true),
            Err(ProtocolError::InvalidCommand { .. })
        ));
        assert!(matches!(
            format_prompt("   \n ", true),
            Err(ProtocolError::InvalidCommand { .. })
        ));

        // Control characters (NUL, Ctrl+C, bare ESC, C1 CSI) are refused.
        for bad in ["bad\0text", "stop\x03now", "esc\x1b[31m", "c1\u{009b}201~"] {
            assert!(
                matches!(format_prompt(bad, true), Err(ProtocolError::InvalidCommand { .. })),
                "should reject {bad:?}"
            );
        }

        // Oversized input rejected before wrapping.
        let huge = "a".repeat(MAX_PTY_CHUNK + 1);
        assert!(matches!(
            format_prompt(&huge, true),
            Err(ProtocolError::PayloadTooLarge { .. })
        ));
        Ok(())
    }

    #[test]
    fn detect_draft_ignores_claude_dim_placeholder_and_empty_box() {
        let rule = "─".repeat(40);
        let claude_idle = format!(
            "\x1b[2J\x1b[H\r\n{rule}\r\n\x1b[39m❯\u{00a0}\x1b[2mTry \"write a test\"\x1b[22m\r\n{rule}\r\n\x1b[3;3H"
        );
        assert_eq!(detect_draft(&term_with(&claude_idle)), None);

        let empty = format!("\x1b[2J\x1b[H\r\n{rule}\r\n❯ \r\n{rule}\r\n\x1b[3;3H");
        assert_eq!(detect_draft(&term_with(&empty)), None);
    }

    #[test]
    fn detect_draft_ignores_agy_muted_rgb_placeholder_but_catches_bright_rgb_draft() {
        let rule = "─".repeat(40);
        let agy_idle = format!(
            "\x1b[2J\x1b[H\r\n{rule}\r\n\x1b[38;2;122;162;247m>\x1b[m \x1b[38;2;126;134;173mAccept-edits mode: file edits auto-approved\x1b[m\r\n{rule}\r\n\x1b[3;3H"
        );
        assert_eq!(detect_draft(&term_with(&agy_idle)), None);

        // Bright/saturated RGB draft even if the user moved the cursor back to column 2.
        let bright_rgb_at_start = format!(
            "\x1b[2J\x1b[H\r\n{rule}\r\n\x1b[38;2;122;162;247m>\x1b[m \x1b[38;2;100;180;255m@main.rs\x1b[m\r\n{rule}\r\n\x1b[3;3H"
        );
        assert_eq!(
            detect_draft(&term_with(&bright_rgb_at_start)).as_deref(),
            Some("@main.rs")
        );
    }

    #[test]
    fn detect_draft_catches_single_line_multiline_and_cursor_at_start_drafts() {
        let rule = "─".repeat(40);
        let single = format!(
            "\x1b[2J\x1b[H\r\n{rule}\r\n❯ my half typed prompt\r\n{rule}\r\n\x1b[3;24H"
        );
        assert_eq!(
            detect_draft(&term_with(&single)).as_deref(),
            Some("my half typed prompt")
        );

        let cursor_at_start = format!(
            "\x1b[2J\x1b[H\r\n{rule}\r\n❯ draft at col 2\r\n{rule}\r\n\x1b[3;3H"
        );
        assert_eq!(
            detect_draft(&term_with(&cursor_at_start)).as_deref(),
            Some("draft at col 2")
        );

        let multi = format!(
            "\x1b[2J\x1b[H\r\n{rule}\r\n❯ line one\r\nline two\r\n{rule}\r\n\x1b[4;9H"
        );
        assert_eq!(
            detect_draft(&term_with(&multi)).as_deref(),
            Some("line one\nline two")
        );
    }

    #[test]
    fn detect_draft_ignores_non_prompt_boxes() {
        let rule = "─".repeat(40);
        let table = format!("\x1b[2J\x1b[H\r\n{rule}\r\nHeader | Value\r\n{rule}\r\n");
        assert_eq!(detect_draft(&term_with(&table)), None);
    }
}
