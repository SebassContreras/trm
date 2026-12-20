//! trm-ui: a native window showing one live shell of `trm-daemon` (running in WSL).

mod blocks;
mod client;
mod keys;
mod palette;
mod transport;

use std::{
    env::{self, VarError},
    time::Duration,
};

use alacritty_terminal::{
    index::{Column, Line, Point},
    term::{TermMode, cell::Flags},
    vte::ansi::Rgb,
};
use client::{Handle, Model, Status};
use gpui_kit::{
    AppContext as _, Context, Div, FocusHandle, Hsla, IntoElement, KeyDownEvent, Pixels, Render,
    TaskExt as _, TitlebarOptions, Window, WindowOptions, div, font,
    prelude::{FluentBuilder as _, InteractiveElement as _, ParentElement as _, Styled as _},
    px, rgb,
};
use keys::{Key, is_paste, key_bytes, paste_bytes};
use trm_proto::MAX_TERMINAL_DIMENSION;

const DAEMON_PATH_VAR: &str = "TRM_WSL_DAEMON";
const FONT_FAMILY: &str = "Cascadia Mono";
const FONT_SIZE: f32 = 15.0;
const LINE_HEIGHT: f32 = 19.0;
const PADDING: f32 = 8.0;
const STATUS_HEIGHT: f32 = 24.0;
const INITIAL_COLS: u16 = 100;
const INITIAL_ROWS: u16 = 30;
const MIN_COLS: u16 = 10;
const MIN_ROWS: u16 = 3;
const REFRESH: Duration = Duration::from_millis(8);

fn main() {
    let daemon_path = match env::var(DAEMON_PATH_VAR) {
        Ok(path) => path,
        Err(VarError::NotPresent) => "trm-daemon".to_owned(),
        Err(VarError::NotUnicode(_)) => {
            eprintln!("trm-ui: {DAEMON_PATH_VAR} is not valid unicode");
            std::process::exit(2);
        }
    };

    gpui_kit::application().run(move |cx| {
        gpui_kit::init(cx);
        let options = WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some("trm".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| TerminalView::new(daemon_path, window, cx))
        })
        .detach_and_log_err(cx);
    });
}

struct TerminalView {
    handle: Handle,
    focus: FocusHandle,
    cell_width: Pixels,
}

impl TerminalView {
    fn new(daemon_path: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let handle = Handle::start(daemon_path, INITIAL_COLS, INITIAL_ROWS);

        // The daemon threads cannot notify GPUI directly, so poll their dirty flag.
        let watched = handle.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(REFRESH).await;
                if watched.take_dirty() && this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();

        let text_system = window.text_system();
        let font_id = text_system.resolve_font(&font(FONT_FAMILY));
        let cell_width = text_system
            .advance(font_id, px(FONT_SIZE), 'm')
            .map_or(px(FONT_SIZE * 0.6), |size| size.width);

        let focus = cx.focus_handle();
        focus.focus(window, cx);

        // Tab never reaches `on_key_down`: GPUI consumes it for focus traversal before
        // key listeners run. Interceptors run first, so Tab is forwarded to the shell here.
        let tab_handle = handle.clone();
        let tab_focus = focus.clone();
        cx.intercept_keystrokes(move |event, window, cx| {
            let keystroke = &event.keystroke;
            if keystroke.key != "tab"
                || keystroke.modifiers.platform
                || keystroke.modifiers.control
                || !tab_focus.is_focused(window)
            {
                return;
            }
            let key = Key {
                name: "tab",
                text: None,
                control: false,
                alt: keystroke.modifiers.alt,
                shift: keystroke.modifiers.shift,
            };
            if let Some(bytes) = key_bytes(&key, false) {
                tab_handle.send_input(bytes);
                cx.stop_propagation();
            }
        })
        .detach();
        Self {
            handle,
            focus,
            cell_width,
        }
    }

    /// Grid size that fits the window, so the shell sees the real terminal size.
    fn fit(&self, window: &Window) -> (u16, u16) {
        let viewport = window.viewport_size();
        let width = viewport.width - px(2.0 * PADDING);
        let height = viewport.height - px(2.0 * PADDING + STATUS_HEIGHT);
        let cols = (width / self.cell_width).floor();
        let rows = (height / px(LINE_HEIGHT)).floor();
        let clamp =
            |value: f32, min: u16| (value.max(0.0) as u16).clamp(min, MAX_TERMINAL_DIMENSION);
        (clamp(cols, MIN_COLS), clamp(rows, MIN_ROWS))
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (cols, rows) = self.fit(window);
        self.handle.resize(cols, rows);

        let (lines, status) = self
            .handle
            .read(|model| (grid_lines(model, self.cell_width), model.status.clone()));
        let background = to_color(palette::BACKGROUND);

        div()
            .id("terminal")
            .key_context("Terminal")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                this.on_key(event, cx);
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(background)
            .font_family(FONT_FAMILY)
            .text_size(px(FONT_SIZE))
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .p(px(PADDING))
                    .flex()
                    .flex_col()
                    .children(lines),
            )
            .child(status_bar(&status))
    }
}

impl TerminalView {
    fn paste(&self, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        let bracketed = self
            .handle
            .read(|model| model.term.mode().contains(TermMode::BRACKETED_PASTE));
        self.handle.send_paste(&paste_bytes(&text, bracketed));
    }

    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.platform {
            return;
        }
        // AltGr arrives as Ctrl+Alt on Windows; when the key produces text, that text wins.
        let text_wins = event.prefer_character_input && keystroke.key_char.is_some();
        let key = Key {
            name: &keystroke.key,
            text: keystroke.key_char.as_deref(),
            control: keystroke.modifiers.control && !text_wins,
            alt: keystroke.modifiers.alt && !text_wins,
            shift: keystroke.modifiers.shift,
        };
        if is_paste(&key) {
            self.paste(cx);
            cx.stop_propagation();
            return;
        }
        let app_cursor = self
            .handle
            .read(|model| model.term.mode().contains(TermMode::APP_CURSOR));
        if let Some(bytes) = key_bytes(&key, app_cursor) {
            self.handle.send_input(bytes);
            cx.stop_propagation();
        }
    }
}

fn to_color(color: Rgb) -> Hsla {
    rgb((u32::from(color.r) << 16) | (u32::from(color.g) << 8) | u32::from(color.b)).into()
}

fn status_bar(status: &Status) -> Div {
    let (text, color) = match status {
        Status::Connecting => ("connecting to trm-daemon…".to_owned(), 0x9d9d9d),
        Status::Running(session) => (format!("session {} · connected", session.0), 0x9d9d9d),
        Status::Exited(Some(code)) => (format!("the shell exited with code {code}"), 0xe5e510),
        Status::Exited(None) => ("the shell was terminated by a signal".to_owned(), 0xe5e510),
        Status::Failed(message) => (message.clone(), 0xf14c4c),
    };
    div()
        .flex_none()
        .h(px(STATUS_HEIGHT))
        .px(px(PADDING))
        .flex()
        .items_center()
        .bg(rgb(0x252526))
        .text_color(rgb(color))
        .text_size(px(12.0))
        .child(text)
}

/// Attributes that change how a run of cells is drawn.
#[derive(Clone, Copy, PartialEq)]
struct Look {
    foreground: Rgb,
    background: Rgb,
    bold: bool,
    italic: bool,
    underline: bool,
    strikeout: bool,
}

struct Run {
    look: Look,
    text: String,
    cells: usize,
    /// A block element drawn as rectangles; such a run always holds exactly one cell.
    block: Option<blocks::Block>,
}

fn grid_lines(model: &Model, cell_width: Pixels) -> Vec<Div> {
    let term = &model.term;
    let colors = term.colors();
    let grid = term.grid();
    let cursor = term.renderable_content().cursor.point;
    let show_cursor = term.mode().contains(TermMode::SHOW_CURSOR);
    let (cols, rows) = (usize::from(model.cols), usize::from(model.rows));

    (0..rows)
        .map(|row| {
            let mut runs: Vec<Run> = Vec::new();
            for col in 0..cols {
                let point = Point::new(Line(row as i32), Column(col));
                let cell = &grid[point];
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    continue;
                }
                let mut foreground = palette::resolve(cell.fg, colors);
                let mut background = palette::resolve(cell.bg, colors);
                if cell.flags.intersects(Flags::INVERSE) != (show_cursor && point == cursor) {
                    std::mem::swap(&mut foreground, &mut background);
                }
                if cell.flags.contains(Flags::HIDDEN) {
                    foreground = background;
                }
                let look = Look {
                    foreground,
                    background,
                    bold: cell.flags.intersects(Flags::BOLD),
                    italic: cell.flags.intersects(Flags::ITALIC),
                    underline: cell.flags.intersects(Flags::ALL_UNDERLINES),
                    strikeout: cell.flags.intersects(Flags::STRIKEOUT),
                };
                let width = if cell.flags.contains(Flags::WIDE_CHAR) {
                    2
                } else {
                    1
                };
                let block = blocks::block(cell.c);
                match runs.last_mut() {
                    Some(run) if block.is_none() && run.block.is_none() && run.look == look => {
                        push_cell(run, cell, width);
                    }
                    _ => {
                        let mut run = Run {
                            look,
                            text: String::new(),
                            cells: 0,
                            block,
                        };
                        push_cell(&mut run, cell, width);
                        runs.push(run);
                    }
                }
            }
            row_element(runs, cell_width)
        })
        .collect()
}

fn push_cell(run: &mut Run, cell: &alacritty_terminal::term::cell::Cell, width: usize) {
    run.text.push(cell.c);
    if let Some(marks) = cell.zerowidth() {
        run.text.extend(marks);
    }
    run.cells += width;
}

fn row_element(runs: Vec<Run>, cell_width: Pixels) -> Div {
    div()
        .flex()
        .flex_row()
        .flex_none()
        .h(px(LINE_HEIGHT))
        .children(runs.into_iter().map(|run| {
            let look = run.look;
            if let Some(block) = &run.block {
                return block_cell(block, look, cell_width);
            }
            div()
                .flex_none()
                .overflow_hidden()
                .whitespace_nowrap()
                .w(cell_width * run.cells as f32)
                .h(px(LINE_HEIGHT))
                .line_height(px(LINE_HEIGHT))
                .bg(to_color(look.background))
                .text_color(to_color(look.foreground))
                .when(look.bold, |d| d.font_weight(gpui_kit::FontWeight::BOLD))
                .when(look.italic, |d| d.italic())
                .when(look.underline, |d| d.underline())
                .when(look.strikeout, |d| d.line_through())
                .child(run.text)
        }))
}

/// One cell of a block element: the background, plus the glyph painted as exact rectangles.
fn block_cell(block: &blocks::Block, look: Look, cell_width: Pixels) -> Div {
    let ink = if block.coverage >= 100 {
        look.foreground
    } else {
        blend(look.foreground, look.background, block.coverage)
    };
    let eighth_x = cell_width / 8.0;
    let eighth_y = px(LINE_HEIGHT / 8.0);
    div()
        .flex_none()
        .relative()
        .overflow_hidden()
        .w(cell_width)
        .h(px(LINE_HEIGHT))
        .bg(to_color(look.background))
        .children(block.rects.iter().map(move |&[x0, y0, x1, y1]| {
            div()
                .absolute()
                .left(eighth_x * f32::from(x0))
                .top(eighth_y * f32::from(y0))
                .w(eighth_x * f32::from(x1 - x0))
                .h(eighth_y * f32::from(y1 - y0))
                .bg(to_color(ink))
        }))
}

/// `foreground` over `background` with the given coverage in percent.
fn blend(foreground: Rgb, background: Rgb, coverage: u8) -> Rgb {
    let mix = |fg: u8, bg: u8| {
        let value = (u16::from(fg) * u16::from(coverage)
            + u16::from(bg) * (100 - u16::from(coverage)))
            / 100;
        u8::try_from(value).unwrap_or(u8::MAX)
    };
    Rgb {
        r: mix(foreground.r, background.r),
        g: mix(foreground.g, background.g),
        b: mix(foreground.b, background.b),
    }
}
