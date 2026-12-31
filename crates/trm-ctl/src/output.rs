//! The only place that writes to stdout.

use std::io::{self, ErrorKind, Write};

use jiff::{Timestamp, tz::TimeZone};
use serde_json::Value;

use crate::CtlError;

pub fn json(value: &Value) -> Result<(), CtlError> {
    text(&format!("{value}\n"))
}

/// Writes one streaming line to stdout. Returns `Ok(false)` when the downstream reader closed
/// the pipe (`BrokenPipe`), so streaming commands can exit cleanly instead of looping forever.
pub fn stream_line(text: &str) -> Result<bool, CtlError> {
    let mut out = io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == ErrorKind::BrokenPipe => Ok(false),
        Err(e) => Err(CtlError::Output(e)),
    }
}

/// Writes one streaming JSON line to stdout; returns `Ok(false)` on `BrokenPipe`.
pub fn stream_json(value: &Value) -> Result<bool, CtlError> {
    stream_line(&format!("{value}\n"))
}

pub fn text(text: &str) -> Result<(), CtlError> {
    let _ = stream_line(text)?;
    Ok(())
}

/// Columns as wide as their longest cell.
pub fn table<const N: usize>(header: [&str; N], rows: &[[String; N]]) -> Result<(), CtlError> {
    text(&layout(header, rows))
}

fn layout<const N: usize>(header: [&str; N], rows: &[[String; N]]) -> String {
    let header = header.map(str::to_owned);
    let lines = || std::iter::once(&header).chain(rows);
    let widths: [usize; N] = std::array::from_fn(|column| {
        lines()
            .map(|cells| cells[column].chars().count())
            .max()
            .unwrap_or(0)
    });
    let mut out = String::new();
    for cells in lines() {
        let mut line = String::new();
        for (cell, width) in cells.iter().zip(widths) {
            line.push_str(&format!("{cell:<width$}  "));
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// `2026-12-24 09:30` in `zone`.
pub fn time(unix_secs: i64, zone: &TimeZone) -> String {
    Timestamp::from_second(unix_secs).map_or_else(
        |_| unix_secs.to_string(),
        |at| {
            at.to_zoned(zone.clone())
                .strftime("%Y-%m-%d %H:%M")
                .to_string()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_fit_their_longest_cell() {
        let row = |a: &str, b: &str| [a.to_owned(), b.to_owned()];
        assert_eq!(
            layout(["ID", "NAME"], &[row("1", "año"), row("1000", "")]),
            "ID    NAME\n1     año\n1000\n"
        );
    }
}
