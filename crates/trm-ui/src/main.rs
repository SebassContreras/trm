//! trm-ui: a native window showing the live workspace of `trm-daemon` (running in WSL):
//! tabs, split panes and one shell per pane.

mod blocks;
mod changes;
mod client;
mod closing;
mod commands;
mod cron;
mod dock;
mod files;
mod geometry;
mod keymap;
mod keys;
mod palette;
mod processes_panel;
mod transport;
mod wsl_path;

use std::{
    env::{self, VarError},
    fs, io,
    path::PathBuf,
    time::Duration,
};

use alacritty_terminal::{
    index::{Column, Line, Point},
    selection::SelectionType,
    term::{TermMode, cell::Flags},
    vte::ansi::Rgb,
};
use client::{Handle, Model, PaneView, Status};
use commands::{Entry, Mode, Palette, items, project_name};
use dock::{DOCK_WIDTH, Dock};
use geometry::{
    Direction, DividerPlace, GridSpot, PanePlace, Rect, grid_spot, neighbor, ratio_for, with_ratio,
};
use gpui_kit::{
    AppContext as _, ClipboardItem, Context, Div, FocusHandle, Hsla, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathPromptOptions, Pixels, Render,
    TaskExt as _, TitlebarOptions, Window, WindowOptions, div, font,
    prelude::{FluentBuilder as _, InteractiveElement as _, ParentElement as _, Styled as _},
    px, rgb,
};
use keymap::{Action, Keymap};
use keys::{Key, is_paste, key_bytes, paste_bytes};
use trm_proto::{
    AgentKind, AgentStatus, CronJobId, MAX_TERMINAL_DIMENSION, ProjectId, SessionId, SplitAxis,
    TabId,
};

const DAEMON_PATH_VAR: &str = "TRM_WSL_DAEMON";
/// A socket other than the default one, to run a development daemon beside the daily one.
const SOCKET_VAR: &str = "TRM_WSL_SOCKET";
const KEYBINDINGS_PATH_VAR: &str = "TRM_KEYBINDINGS";
const FONT_FAMILY: &str = "Cascadia Mono";
const FONT_SIZE: f32 = 15.0;
const LINE_HEIGHT: f32 = 19.0;
/// Space between a pane's border and its text.
const PANE_PADDING: f32 = 6.0;
const PANE_BORDER: f32 = 1.0;
const STATUS_HEIGHT: f32 = 24.0;
const TAB_BAR_HEIGHT: f32 = 32.0;
const SIDEBAR_WIDTH: f32 = 190.0;
const PALETTE_WIDTH: f32 = 560.0;
const PALETTE_ROW_HEIGHT: f32 = 28.0;
const PALETTE_MAX_ROWS: usize = 10;
const INITIAL_COLS: u16 = 100;
const INITIAL_ROWS: u16 = 30;
const MIN_COLS: u16 = 10;
const MIN_ROWS: u16 = 3;
const REFRESH: Duration = Duration::from_millis(8);
/// How often the view asks the daemon what changed behind its back.
const SYNC_EVERY: Duration = Duration::from_secs(3);

const BAR_COLOR: u32 = 0x202024;
const SIDEBAR_COLOR: u32 = 0x161618;
const PALETTE_COLOR: u32 = 0x26262b;
const TAB_ACTIVE_COLOR: u32 = 0x1d1d21;
const BORDER_COLOR: u32 = 0x2c2c32;
const FOCUS_COLOR: u32 = 0x3b82f6;
const UNFOCUSED_BORDER: u32 = 0x28282d;
const DIVIDER_COLOR: u32 = 0x2a2a30;
const TEXT_PRIMARY: u32 = 0xe4e4e7;
const TEXT_COLOR: u32 = 0x9ca3af;
const DANGER_COLOR: u32 = 0xdc2626;
const SELECTION_COLOR: Rgb = Rgb {
    r: 0x26,
    g: 0x4f,
    b: 0x78,
};

/// `TRM_OPEN_DOCK=cron|files` starts with that panel open.
fn initial_dock() -> Option<Dock> {
    match env::var("TRM_OPEN_DOCK").as_deref() {
        Ok("cron") => Some(Dock::Cron),
        Ok("files") => Some(Dock::Files),
        Ok("git") => Some(Dock::Git),
        Ok("processes") => Some(Dock::Processes),
        _ => None,
    }
}

fn main() {
    let daemon_path = variable(DAEMON_PATH_VAR).unwrap_or_else(|| "trm-daemon".to_owned());
    let socket = variable(SOCKET_VAR);
    let (keymap, problems) = load_keymap();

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
            cx.new(|cx| TerminalView::new(daemon_path, socket, keymap, problems, window, cx))
        })
        .detach_and_log_err(cx);
    });
}

/// The value of an environment variable. One that is not text ends the program: ignoring it
/// could connect to the wrong daemon.
fn variable(name: &str) -> Option<String> {
    match env::var(name) {
        Ok(value) => Some(value),
        Err(VarError::NotPresent) => None,
        Err(VarError::NotUnicode(_)) => {
            eprintln!("trm-ui: {name} is not valid unicode");
            std::process::exit(2);
        }
    }
}

/// `%APPDATA%\trm\keybindings.conf`, or the file named by `TRM_KEYBINDINGS`.
fn keybindings_path() -> Option<PathBuf> {
    if let Some(path) = env::var_os(KEYBINDINGS_PATH_VAR) {
        return Some(PathBuf::from(path));
    }
    env::var_os("APPDATA").map(|dir| PathBuf::from(dir).join("trm").join("keybindings.conf"))
}

/// The shortcuts, with the user's overrides applied, and what was wrong with them.
fn load_keymap() -> (Keymap, Vec<String>) {
    let Some(path) = keybindings_path() else {
        return (Keymap::defaults(), Vec::new());
    };
    match fs::read_to_string(&path) {
        Ok(text) => {
            let (keymap, mut problems) = Keymap::with_overrides(&text);
            for problem in &mut problems {
                *problem = format!("{}: {problem}", path.display());
            }
            (keymap, problems)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (Keymap::defaults(), Vec::new()),
        Err(e) => (
            Keymap::defaults(),
            vec![format!("cannot read {}: {e}", path.display())],
        ),
    }
}

/// A divider being dragged.
struct Drag {
    tab: TabId,
    divider: DividerPlace,
}

struct TerminalView {
    handle: Handle,
    focus: FocusHandle,
    cell_width: Pixels,
    keymap: Keymap,
    /// Problems found in the keybindings file, shown until the first successful action.
    keymap_problems: Vec<String>,
    drag: Option<Drag>,
    /// The pane whose text is being selected with the mouse.
    selecting: Option<SessionId>,
    /// The command palette, while it is open.
    palette: Option<Palette>,
    /// The panel docked on the right, if one is open.
    dock: Option<Dock>,
    /// The job whose runs the cron panel lists.
    cron_selected: Option<CronJobId>,
    /// State of the process control panel (filter, sort, bulk selection).
    processes: processes_panel::ProcessesState,
    /// Where the panes and dividers were drawn last frame, for focus moves and drags.
    placed_panes: Vec<PanePlace>,
    placed_dividers: Vec<DividerPlace>,
}

impl TerminalView {
    fn new(
        daemon_path: String,
        socket: Option<String>,
        keymap: Keymap,
        keymap_problems: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let handle = Handle::start(daemon_path, socket, INITIAL_COLS, INITIAL_ROWS);

        // The daemon threads cannot notify GPUI directly, so poll their dirty flag.
        let watched = handle.clone();
        cx.spawn_in(window, async move |this, cx| {
            let mut last_sync = std::time::Instant::now();
            loop {
                cx.background_executor().timer(REFRESH).await;
                if last_sync.elapsed() >= SYNC_EVERY {
                    watched.refresh();
                    last_sync = std::time::Instant::now();
                }
                let dirty = watched.take_dirty();
                if !dirty {
                    continue;
                }
                let updated = this.update(cx, |_, cx| cx.notify());
                if updated.is_err() {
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

        // Shortcuts are matched before GPUI sees the key: Tab never reaches `on_key_down`
        // because GPUI consumes it for focus traversal. A plain Tab is forwarded to the shell.
        let view = cx.entity();
        let tab_handle = handle.clone();
        let tab_focus = focus.clone();
        cx.intercept_keystrokes(move |event, window, cx| {
            if !tab_focus.is_focused(window) {
                return;
            }
            let keystroke = &event.keystroke;
            let modifiers = &keystroke.modifiers;
            if modifiers.platform {
                return;
            }
            let bound = view.read(cx).keymap.lookup(
                &keystroke.key,
                modifiers.control,
                modifiers.alt,
                modifiers.shift,
            );
            // While the palette is open it owns the keyboard; only its own shortcut works.
            let palette_open = view.read(cx).palette.is_some();
            // So does the question before closing a tab, which no shortcut may skip.
            if tab_handle.read(asks_to_close) {
                return;
            }
            if let Some(action) = bound.filter(|a| !palette_open || *a == Action::Palette) {
                view.update(cx, |this, cx| this.run(action, cx));
                cx.stop_propagation();
                return;
            }
            if palette_open {
                return;
            }
            if keystroke.key == "tab" && !modifiers.control {
                let key = Key {
                    name: "tab",
                    text: None,
                    control: false,
                    alt: modifiers.alt,
                    shift: modifiers.shift,
                };
                if let (Some(bytes), Some(session)) =
                    (key_bytes(&key, false), tab_handle.read(|m| m.focused))
                {
                    tab_handle.send_input(session, bytes);
                    cx.stop_propagation();
                }
            }
        })
        .detach();

        Self {
            handle,
            focus,
            cell_width,
            keymap,
            keymap_problems,
            drag: None,
            selecting: None,
            palette: None,
            dock: initial_dock(),
            cron_selected: None,
            processes: processes_panel::ProcessesState::default(),
            placed_panes: Vec::new(),
            placed_dividers: Vec::new(),
        }
    }

    /// Grid size that fits a pane of this pixel size.
    fn fit(&self, rect: Rect) -> (u16, u16) {
        let inner = 2.0 * (PANE_PADDING + PANE_BORDER);
        let cols = ((rect.w - inner) / f32::from(self.cell_width)).floor();
        let rows = ((rect.h - inner) / LINE_HEIGHT).floor();
        let clamp =
            |value: f32, min: u16| (value.max(0.0) as u16).clamp(min, MAX_TERMINAL_DIMENSION);
        (clamp(cols, MIN_COLS), clamp(rows, MIN_ROWS))
    }

    fn run(&mut self, action: Action, cx: &mut Context<Self>) {
        self.keymap_problems.clear();
        match action {
            Action::SplitRight => self.handle.split_focused(SplitAxis::Horizontal),
            Action::SplitDown => self.handle.split_focused(SplitAxis::Vertical),
            Action::ClosePane => self.handle.close_focused(),
            Action::NewTab => self.handle.new_tab(),
            Action::CloseTab => {
                if let Some(tab) = self.handle.read(|m| m.active_tab) {
                    self.handle.close_tab(tab);
                }
            }
            Action::NextTab => self.cycle_tab(1),
            Action::PreviousTab => self.cycle_tab(-1),
            Action::FocusLeft => self.move_focus(Direction::Left),
            Action::FocusRight => self.move_focus(Direction::Right),
            Action::FocusUp => self.move_focus(Direction::Up),
            Action::FocusDown => self.move_focus(Direction::Down),
            Action::ToggleCron => self.toggle_dock(Dock::Cron),
            Action::ToggleFiles => self.toggle_dock(Dock::Files),
            Action::ToggleGit => self.toggle_dock(Dock::Git),
            Action::ToggleProcesses => self.toggle_dock(Dock::Processes),
            Action::Palette => {
                self.palette = if self.palette.is_some() {
                    None
                } else {
                    Some(Palette::new())
                };
            }
        }
        cx.notify();
    }

    fn dock_width(&self) -> f32 {
        if self.dock.is_some() { DOCK_WIDTH } else { 0.0 }
    }

    fn toggle_dock(&mut self, dock: Dock) {
        self.dock = if self.dock == Some(dock) {
            None
        } else {
            Some(dock)
        };
    }

    /// Opens the job-creation prompt for the active project.
    fn open_cron_form(&mut self, project: Option<ProjectId>) {
        if project.is_none() {
            self.keymap_problems
                .push("open a project before scheduling a job".to_owned());
            return;
        }
        let mut palette = Palette::new();
        palette.ask_for_cron_job();
        self.palette = Some(palette);
    }

    /// Opens the time-zone prompt, starting from the current zone.
    fn open_timezone_form(&mut self) {
        let current = self.handle.read(|m| m.timezone.clone()).unwrap_or_default();
        let mut palette = Palette::new();
        palette.ask_for_timezone(&current);
        self.palette = Some(palette);
    }

    /// The projects as the palette lists them.
    fn project_choices(&self) -> Vec<(ProjectId, String)> {
        self.handle
            .read(|m| m.projects.iter().map(|p| (p.id, p.name.clone())).collect())
    }

    /// Handles a key while the palette is open. Returns `true` if the key was consumed.
    fn on_palette_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let Some(mut palette) = self.palette.take() else {
            return false;
        };
        let keystroke = &event.keystroke;
        let list = items(&self.keymap, &self.project_choices(), &palette.query);
        let mut keep = true;
        match (keystroke.key.as_str(), palette.mode) {
            ("escape", _) => keep = false,
            ("up", _) => palette.step(-1, list.len()),
            ("down", _) => palette.step(1, list.len()),
            ("backspace", _) => palette.backspace(),
            ("enter", Mode::Commands) => {
                if let Some(item) = list.get(palette.selected) {
                    match item.entry {
                        Entry::NewProject => palette.ask_for_project_folder(),
                        Entry::NewCronJob => palette.ask_for_cron_job(),
                        Entry::SetTimezone => {
                            let current =
                                self.handle.read(|m| m.timezone.clone()).unwrap_or_default();
                            palette.ask_for_timezone(&current);
                        }
                        entry => {
                            keep = false;
                            self.run_entry(entry, cx);
                        }
                    }
                }
            }
            ("enter", Mode::NewCronJob) => {
                keep = false;
                let project = self.handle.read(|m| m.active_project());
                match (project, cron::parse_form(&palette.query)) {
                    (Some(project), Ok(form)) => self.handle.cron_create(
                        project,
                        form.name,
                        form.schedule,
                        form.command,
                        form.mode,
                    ),
                    (None, _) => self
                        .keymap_problems
                        .push("open a project before scheduling a job".to_owned()),
                    (_, Err(problem)) => self.keymap_problems.push(problem),
                }
                // Show the result where it will appear.
                self.dock = Some(Dock::Cron);
            }
            ("enter", Mode::SetTimezone) => {
                keep = false;
                self.handle.set_timezone(palette.query.trim().to_owned());
                self.dock = Some(Dock::Cron);
            }
            ("enter", Mode::NewProject) => {
                keep = false;
                let root = palette.query.trim().to_owned();
                match project_name(&root) {
                    Some(name) => self.handle.new_project(name, root),
                    None => self
                        .keymap_problems
                        .push("a project needs a folder, like /home/you/code/app".to_owned()),
                }
            }
            _ => {
                let plain = !(keystroke.modifiers.control || keystroke.modifiers.alt);
                if let (true, Some(text)) = (plain, keystroke.key_char.as_deref()) {
                    palette.type_text(text);
                }
            }
        }
        if keep {
            self.palette = Some(palette);
        }
        cx.notify();
        true
    }

    fn run_entry(&mut self, entry: Entry, cx: &mut Context<Self>) {
        match entry {
            Entry::Action(action) => self.run(action, cx),
            Entry::SwitchProject(project) => self.handle.select_project(project),
            Entry::NewProject | Entry::NewCronJob | Entry::SetTimezone => {}
        }
    }

    fn cycle_tab(&self, step: isize) {
        let (tabs, active) = self.handle.read(|m| {
            let ids: Vec<TabId> = m.visible_tabs().iter().map(|t| t.id).collect();
            (ids, m.active_tab)
        });
        let Some(current) = active.and_then(|id| tabs.iter().position(|t| *t == id)) else {
            return;
        };
        let count = tabs.len() as isize;
        let next = (current as isize + step).rem_euclid(count);
        if let Some(tab) = tabs.get(next as usize) {
            self.handle.select_tab(*tab);
        }
    }

    fn move_focus(&self, direction: Direction) {
        let Some(from) = self.handle.read(|m| m.focused) else {
            return;
        };
        if let Some(target) = neighbor(&self.placed_panes, from, direction) {
            self.handle.focus(target);
        }
    }

    fn paste(&self, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        let target = self.handle.read(|m| {
            let id = m.focused?;
            let bracketed = m
                .panes
                .get(&id)?
                .term
                .mode()
                .contains(TermMode::BRACKETED_PASTE);
            Some((id, bracketed))
        });
        if let Some((session, bracketed)) = target {
            self.handle
                .send_paste(session, &paste_bytes(&text, bracketed));
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.platform {
            return;
        }
        if self.handle.read(asks_to_close) {
            match keystroke.key.as_str() {
                "enter" => self.handle.answer_closing(true),
                "escape" => self.handle.answer_closing(false),
                _ => {}
            }
            cx.stop_propagation();
            return;
        }
        if self.on_palette_key(event, cx) {
            cx.stop_propagation();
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
        let target = self.handle.read(|m| {
            let id = m.focused?;
            let app_cursor = m.panes.get(&id)?.term.mode().contains(TermMode::APP_CURSOR);
            Some((id, app_cursor))
        });
        let Some((session, app_cursor)) = target else {
            return;
        };
        if let Some(bytes) = key_bytes(&key, app_cursor) {
            self.handle.clear_selection(session);
            self.handle.send_input(session, bytes);
            cx.stop_propagation();
        }
    }

    /// The character of `pane` under a window position.
    fn spot(&self, pane: SessionId, position: gpui_kit::Point<Pixels>) -> Option<GridSpot> {
        let rect = self.placed_panes.iter().find(|p| p.id == pane)?.rect;
        let (cols, rows) = self
            .handle
            .read(|m| m.panes.get(&pane).map(|p| (p.cols, p.rows)))?;
        let inset = PANE_BORDER + PANE_PADDING;
        let pointer = (
            f32::from(position.x) - SIDEBAR_WIDTH - rect.x - inset,
            f32::from(position.y) - TAB_BAR_HEIGHT - rect.y - inset,
        );
        let cell = (f32::from(self.cell_width), LINE_HEIGHT);
        Some(grid_spot(pointer, cell, cols, rows))
    }

    /// A click starts a selection: by character, by word (double) or by line (triple).
    fn on_pane_press(&mut self, pane: SessionId, event: &MouseDownEvent) {
        self.handle.focus(pane);
        if let Some(spot) = self.spot(pane, event.position) {
            let kind = match event.click_count {
                0 | 1 => SelectionType::Simple,
                2 => SelectionType::Semantic,
                _ => SelectionType::Lines,
            };
            self.handle.start_selection(pane, kind, spot);
            self.selecting = Some(pane);
        }
    }

    fn on_select_drag(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(pane) = self.selecting else { return };
        if event.pressed_button != Some(MouseButton::Left) {
            // The button was released outside the window.
            return self.end_selection(cx);
        }
        if let Some(spot) = self.spot(pane, event.position) {
            self.handle.extend_selection(pane, spot);
        }
    }

    /// Selecting is copying, as in other terminals.
    fn end_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(pane) = self.selecting.take()
            && let Some(text) = self.handle.finish_selection(pane)
        {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn on_divider_press(&mut self, index: usize, cx: &mut Context<Self>) {
        let (Some(divider), Some(tab)) = (
            self.placed_dividers.get(index).cloned(),
            self.handle.read(|m| m.active_tab),
        ) else {
            return;
        };
        self.drag = Some(Drag { tab, divider });
        cx.notify();
    }

    fn on_drag(&mut self, event: &MouseMoveEvent) {
        let Some(drag) = &self.drag else { return };
        if event.pressed_button != Some(MouseButton::Left) {
            return self.end_drag();
        }
        // The pane area starts right of the sidebar and right below the tab bar.
        let pointer = (
            f32::from(event.position.x) - SIDEBAR_WIDTH,
            f32::from(event.position.y) - TAB_BAR_HEIGHT,
        );
        let ratio = ratio_for(&drag.divider, pointer);
        let tab = drag.tab;
        let path = drag.divider.path.clone();
        if let Some(layout) = self.handle.read(|m| m.active_layout().cloned()) {
            self.handle
                .preview_layout(tab, with_ratio(&layout, &path, ratio));
        }
    }

    fn end_drag(&mut self) {
        if let Some(drag) = self.drag.take() {
            self.handle.commit_layout(drag.tab);
        }
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let area = Rect::new(
            0.0,
            0.0,
            (f32::from(viewport.width) - SIDEBAR_WIDTH - self.dock_width()).max(0.0),
            (f32::from(viewport.height) - TAB_BAR_HEIGHT - STATUS_HEIGHT).max(0.0),
        );

        let layout = self.handle.read(|m| m.active_layout().cloned());
        let (panes, dividers) = layout
            .as_ref()
            .map(|layout| geometry::place(layout, area))
            .unwrap_or_default();
        self.placed_panes = panes.clone();
        self.placed_dividers = dividers.clone();

        // The shells must see the size they are really drawn at.
        for place in &panes {
            let (cols, rows) = self.fit(place.rect);
            self.handle.resize(place.id, cols, rows);
        }

        let focused = self.handle.read(|m| m.focused);
        let pane_elements: Vec<Div> = panes
            .iter()
            .map(|place| {
                let is_focused = focused == Some(place.id);
                let id = place.id;
                let lines = self.handle.read(|m| {
                    m.panes
                        .get(&id)
                        .map(|pane| grid_lines(pane, is_focused, self.cell_width))
                        .unwrap_or_default()
                });
                pane_box(place.rect, is_focused)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                            this.on_pane_press(id, event);
                            cx.notify();
                        }),
                    )
                    .children(lines)
            })
            .collect();

        let divider_elements: Vec<Div> = dividers
            .iter()
            .enumerate()
            .map(|(index, place)| {
                let element = absolute_box(place.rect).bg(rgb(DIVIDER_COLOR));
                let element = match place.axis {
                    SplitAxis::Horizontal => element.cursor_col_resize(),
                    SplitAxis::Vertical => element.cursor_row_resize(),
                };
                element.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                        this.on_divider_press(index, cx);
                    }),
                )
            })
            .collect();

        let (tabs, active_tab, active_project, status, notice) = self.handle.read(|m| {
            let tabs: Vec<(TabId, String, Option<AgentState>)> = m
                .visible_tabs()
                .iter()
                .map(|t| (t.id, t.title.clone(), m.tab_agent(t.id)))
                .collect();
            (
                tabs,
                m.active_tab,
                m.active_project(),
                m.status.clone(),
                m.notice.clone(),
            )
        });
        let tab_buttons: Vec<Div> = tabs
            .into_iter()
            .map(|(id, title, agent)| {
                let active = active_tab == Some(id);
                div()
                    .flex_none()
                    .px(px(12.0))
                    .h_full()
                    .flex()
                    .items_center()
                    .text_size(px(13.0))
                    .text_color(rgb(if active { 0xffffff } else { TEXT_COLOR }))
                    .bg(rgb(if active { TAB_ACTIVE_COLOR } else { BAR_COLOR }))
                    .cursor_pointer()
                    .gap(px(6.0))
                    .child(title)
                    .children(agent.map(|state| status_dot(state.1)))
                    .child(
                        div()
                            .flex_none()
                            .size(px(18.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(3.0))
                            .text_color(rgb(TEXT_COLOR))
                            .hover(|d| d.bg(rgb(DIVIDER_COLOR)).text_color(rgb(0xffffff)))
                            .child("×")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                    // The click must not also select the tab.
                                    cx.stop_propagation();
                                    this.handle.close_tab(id);
                                    cx.notify();
                                }),
                            ),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                            this.handle.select_tab(id);
                            cx.notify();
                        }),
                    )
            })
            .collect();

        let message = status_text(&status, notice.as_deref(), &self.keymap_problems);

        let tab_bar = div()
            .flex_none()
            .h(px(TAB_BAR_HEIGHT))
            .flex()
            .flex_row()
            .items_center()
            .bg(rgb(BAR_COLOR))
            .children(tab_buttons)
            .child(
                div()
                    .flex_none()
                    .px(px(12.0))
                    .h_full()
                    .flex()
                    .items_center()
                    .text_size(px(16.0))
                    .text_color(rgb(TEXT_COLOR))
                    .cursor_pointer()
                    .child("+")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                            this.handle.new_tab();
                            cx.notify();
                        }),
                    ),
            );

        let no_tabs = (status == Status::Connected && active_tab.is_none()).then(|| {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(13.0))
                .text_color(rgb(TEXT_COLOR))
                .child("This project has no open tabs. Press + to open one.")
        });
        let pane_area = div()
            .flex_1()
            .relative()
            .overflow_hidden()
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, cx| {
                this.on_drag(event);
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _window, cx| {
                    this.end_drag();
                    cx.notify();
                }),
            )
            .children(no_tabs)
            .children(pane_elements)
            .children(divider_elements);

        let sidebar = self.sidebar(active_project, cx);
        self.handle.watch_git(if self.dock == Some(Dock::Git) {
            active_project
        } else {
            None
        });
        self.handle
            .watch_processes(self.dock == Some(Dock::Processes));
        let dock_panel = self.dock.map(|dock| self.dock_panel(dock, cx));
        let active_tab = self.handle.read(|m| m.active_tab);
        let footer = self.footer_launchers(active_tab, cx);
        let overlay = self.palette_overlay();
        let question = self.closing_question(cx);

        div()
            .id("terminal")
            .key_context("Terminal")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                this.on_key(event, cx);
            }))
            // On the whole window, so a selection goes on when the pointer leaves its pane.
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, cx| {
                this.on_select_drag(event, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _window, cx| this.end_selection(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _window, cx| this.end_selection(cx)),
            )
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(to_color(palette::BACKGROUND))
            .font_family(FONT_FAMILY)
            .text_size(px(FONT_SIZE))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .child(sidebar)
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .child(tab_bar)
                            .child(pane_area),
                    )
                    .children(dock_panel),
            )
            .child(footer)
            .child(status_bar(&message))
            .children(overlay)
            .children(question)
    }
}

impl TerminalView {
    /// The project list on the left edge.
    fn sidebar(&self, active_project: Option<ProjectId>, cx: &mut Context<Self>) -> Div {
        let entry = |label: String, active: bool| {
            div()
                .flex_none()
                .h(px(28.0))
                .px(px(12.0))
                .flex()
                .items_center()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(px(13.0))
                .text_color(rgb(if active { 0xffffff } else { TEXT_COLOR }))
                .bg(rgb(if active {
                    TAB_ACTIVE_COLOR
                } else {
                    SIDEBAR_COLOR
                }))
                .cursor_pointer()
                .child(div().flex_1().min_w(px(0.0)).overflow_hidden().child(label))
        };
        let projects: Vec<Div> = self
            .project_choices()
            .into_iter()
            .map(|(id, name)| {
                // One circle per state its agents are in: enough to see where to look.
                let states = self.handle.read(|m| m.project_states(id));
                let dots = div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .gap(px(4.0))
                    .pl(px(8.0))
                    .children(states.into_iter().map(status_dot));
                entry(name, active_project == Some(id))
                    .child(dots)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                            this.handle.select_project(id);
                            cx.notify();
                        }),
                    )
            })
            .collect();
        div()
            .flex_none()
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(SIDEBAR_COLOR))
            .child(
                div()
                    .flex_none()
                    .h(px(TAB_BAR_HEIGHT))
                    .px(px(12.0))
                    .border_b_1()
                    .border_color(rgb(BORDER_COLOR))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(TEXT_COLOR))
                            .child("PROJECTS"),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(px(24.0))
                            .h(px(24.0))
                            .rounded(px(4.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(14.0))
                            .text_color(rgb(TEXT_PRIMARY))
                            .bg(rgb(BAR_COLOR))
                            .cursor_pointer()
                            .child("+")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                    this.pick_project_folder(cx);
                                }),
                            ),
                    ),
            )
            .children(projects)
    }

    fn footer_launchers(&self, active_tab: Option<TabId>, cx: &mut Context<Self>) -> Div {
        let enabled = active_tab.is_some();
        let launcher = |label: &'static str, cmd: Option<Vec<String>>| {
            let mut btn = div()
                .flex_none()
                .h(px(24.0))
                .px(px(10.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(rgb(BORDER_COLOR))
                .bg(rgb(if enabled { BAR_COLOR } else { SIDEBAR_COLOR }))
                .flex()
                .items_center()
                .text_size(px(11.0))
                .text_color(rgb(if enabled { TEXT_PRIMARY } else { 0x6b7280 }))
                .child(format!("+ {label}"));
            if enabled {
                btn = btn.cursor_pointer().on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                        this.handle.launch_bottom(cmd.clone());
                        cx.notify();
                    }),
                );
            }
            btn
        };
        let hint = if enabled {
            "Opens in a bottom row of the active tab"
        } else {
            "Open a tab to launch an agent or shell"
        };
        div()
            .flex_none()
            .h(px(32.0))
            .px(px(12.0))
            .bg(rgb(SIDEBAR_COLOR))
            .border_t_1()
            .border_color(rgb(BORDER_COLOR))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(launcher("claude", Some(vec!["claude".to_owned()])))
            .child(launcher("agy", Some(vec!["agy".to_owned()])))
            .child(launcher("shell", None))
            .child(
                div()
                    .flex_1()
                    .pl(px(8.0))
                    .text_size(px(11.0))
                    .text_color(rgb(0x6b7280))
                    .child(hint),
            )
    }

    fn pick_project_folder(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Select project folder".into()),
        });
        let handle = self.handle.clone();
        let distro = env::var("WSL_DISTRO_NAME").ok();
        cx.spawn(async move |_this, _cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(chosen) = paths.into_iter().next() else {
                return;
            };
            let raw = chosen.to_string_lossy().into_owned();
            match wsl_path::classify(&raw, distro.as_deref()) {
                wsl_path::WindowsPathKind::WslLinux(linux_path) => {
                    let name = wsl_path::folder_name(&linux_path);
                    handle.new_project(name, linux_path);
                }
                wsl_path::WindowsPathKind::DrivePath(win_path) => {
                    handle.resolve_windows_path(win_path);
                }
                wsl_path::WindowsPathKind::OtherDistro(other) => {
                    handle.set_notice(format!(
                        "Distro {other:?} is not the active WSL distro (multi-node support is planned in Epic #8)."
                    ));
                }
                wsl_path::WindowsPathKind::Unsupported(reason) => {
                    handle.set_notice(format!("Unsupported folder path: {reason}"));
                }
            }
        })
        .detach();
    }

    /// The question before closing a tab where something is running.
    fn closing_question(&self, cx: &mut Context<Self>) -> Option<Div> {
        let (title, losses) = self.handle.read(|m| {
            let closing = m.closing.as_ref()?;
            let title = m.tabs.iter().find(|t| t.id == closing.tab)?.title.clone();
            Some((title, closing.losses.clone()?))
        })?;
        let button = |label: &'static str, color: u32, close: bool| {
            div()
                .flex_none()
                .px(px(12.0))
                .h(px(28.0))
                .flex()
                .items_center()
                .rounded(px(4.0))
                .bg(rgb(color))
                .text_color(rgb(0xffffff))
                .cursor_pointer()
                .child(label)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                        cx.stop_propagation();
                        this.handle.answer_closing(close);
                        cx.notify();
                    }),
                )
        };
        let buttons = div()
            .flex()
            .flex_row()
            .justify_end()
            .gap(px(8.0))
            .child(button("Cancel (Esc)", DIVIDER_COLOR, false))
            .child(button("Close tab (Enter)", DANGER_COLOR, true));
        Some(
            div()
                .absolute()
                .top(px(70.0))
                .left_0()
                .right_0()
                .flex()
                .flex_row()
                .justify_center()
                .child(
                    div()
                        .w(px(PALETTE_WIDTH))
                        .p(px(16.0))
                        .flex()
                        .flex_col()
                        .gap(px(12.0))
                        .bg(rgb(PALETTE_COLOR))
                        .border(px(1.0))
                        .border_color(rgb(FOCUS_COLOR))
                        .text_size(px(13.0))
                        .text_color(rgb(0xffffff))
                        .child(format!("Close the tab \u{201c}{title}\u{201d}?"))
                        .child(format!("This ends {losses}."))
                        .child(buttons),
                ),
        )
    }

    /// The palette box, when it is open.
    fn palette_overlay(&self) -> Option<Div> {
        let palette = self.palette.as_ref()?;
        let (prompt, rows): (String, Vec<(String, Option<String>, bool)>) = match palette.mode {
            Mode::NewProject => (
                format!("Project folder (a WSL path): {}", palette.query),
                Vec::new(),
            ),
            Mode::NewCronJob => (
                format!("Job: {}", palette.query),
                vec![(cron::FORM_HINT.to_owned(), None, false)],
            ),
            Mode::SetTimezone => (
                format!("Time zone: {}", palette.query),
                vec![(
                    "an IANA name, like Europe/Madrid, America/New_York or UTC".to_owned(),
                    None,
                    false,
                )],
            ),
            Mode::Commands => {
                let list = items(&self.keymap, &self.project_choices(), &palette.query);
                let rows = list
                    .into_iter()
                    .take(PALETTE_MAX_ROWS)
                    .enumerate()
                    .map(|(index, item)| (item.label, item.shortcut, index == palette.selected))
                    .collect();
                (format!("> {}", palette.query), rows)
            }
        };
        let row = |label: String, shortcut: Option<String>, selected: bool| {
            div()
                .flex_none()
                .h(px(PALETTE_ROW_HEIGHT))
                .px(px(12.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .text_size(px(13.0))
                .text_color(rgb(if selected { 0xffffff } else { TEXT_COLOR }))
                .bg(rgb(if selected { FOCUS_COLOR } else { PALETTE_COLOR }))
                .child(label)
                .child(shortcut.unwrap_or_default())
        };
        Some(
            div()
                .absolute()
                .top(px(70.0))
                .left_0()
                .right_0()
                .flex()
                .flex_row()
                .justify_center()
                .child(
                    div()
                        .w(px(PALETTE_WIDTH))
                        .flex()
                        .flex_col()
                        .bg(rgb(PALETTE_COLOR))
                        .border(px(1.0))
                        .border_color(rgb(FOCUS_COLOR))
                        .child(
                            div()
                                .flex_none()
                                .h(px(34.0))
                                .px(px(12.0))
                                .flex()
                                .items_center()
                                .text_size(px(14.0))
                                .text_color(rgb(0xffffff))
                                .child(prompt),
                        )
                        .children(
                            rows.into_iter()
                                .map(|(label, shortcut, selected)| row(label, shortcut, selected)),
                        ),
                ),
        )
    }
}

type AgentState = (AgentKind, AgentStatus);

/// Whether the user is being asked before a tab is closed.
fn asks_to_close(model: &Model) -> bool {
    model.closing.as_ref().is_some_and(|c| c.losses.is_some())
}

fn status_color(status: AgentStatus) -> u32 {
    match status {
        AgentStatus::WaitingApproval => 0xe5a50a,
        AgentStatus::Working => 0x3b82f6,
        AgentStatus::Done => 0x22c55e,
        AgentStatus::Idle => 0x888888,
    }
}

fn status_dot(status: AgentStatus) -> Div {
    div()
        .flex_none()
        .size(px(8.0))
        .rounded_full()
        .bg(rgb(status_color(status)))
}

/// A box at `rect`, positioned absolutely inside the pane area.
fn absolute_box(rect: Rect) -> Div {
    div()
        .absolute()
        .left(px(rect.x))
        .top(px(rect.y))
        .w(px(rect.w))
        .h(px(rect.h))
}

fn pane_box(rect: Rect, focused: bool) -> Div {
    absolute_box(rect)
        .overflow_hidden()
        .border(px(PANE_BORDER))
        .border_color(rgb(if focused {
            FOCUS_COLOR
        } else {
            UNFOCUSED_BORDER
        }))
        .p(px(PANE_PADDING))
        .flex()
        .flex_col()
}

fn status_text(status: &Status, notice: Option<&str>, keymap_problems: &[String]) -> (String, u32) {
    match status {
        Status::Connecting => ("connecting to trm-daemon…".to_owned(), TEXT_COLOR),
        Status::Failed(message) => (message.clone(), 0xf14c4c),
        Status::Connected => {
            if let Some(problem) = keymap_problems.first() {
                (format!("keybindings: {problem}"), 0xe5e510)
            } else if let Some(notice) = notice {
                (notice.to_owned(), 0xe5e510)
            } else {
                ("connected".to_owned(), TEXT_COLOR)
            }
        }
    }
}

fn status_bar((text, color): &(String, u32)) -> Div {
    div()
        .flex_none()
        .h(px(STATUS_HEIGHT))
        .px(px(PANE_PADDING + 2.0))
        .flex()
        .items_center()
        .bg(rgb(BAR_COLOR))
        .text_color(rgb(*color))
        .text_size(px(12.0))
        .child(text.clone())
}

fn to_color(color: Rgb) -> Hsla {
    rgb((u32::from(color.r) << 16) | (u32::from(color.g) << 8) | u32::from(color.b)).into()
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

fn grid_lines(pane: &PaneView, focused: bool, cell_width: Pixels) -> Vec<Div> {
    let term = &pane.term;
    let colors = term.colors();
    let grid = term.grid();
    let content = term.renderable_content();
    let (cursor, selection) = (content.cursor.point, content.selection);
    let show_cursor = focused && term.mode().contains(TermMode::SHOW_CURSOR);
    let (cols, rows) = (usize::from(pane.cols), usize::from(pane.rows));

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
                if selection.is_some_and(|range| range.contains(point)) {
                    background = SELECTION_COLOR;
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
