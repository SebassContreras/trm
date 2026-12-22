//! trm-ui: a native window showing the live workspace of `trm-daemon` (running in WSL):
//! tabs, split panes and one shell per pane.

mod blocks;
mod changes;
mod client;
mod closing;
mod commands;
mod cron;
mod daemons;
mod files;
mod geometry;
mod keymap;
mod keys;
mod palette;
mod processes_panel;
mod transport;
mod workbench;
mod wsl_path;

use std::{
    env::{self, VarError},
    fs, io,
    path::PathBuf,
    time::Duration,
};

use alacritty_terminal::{
    index::{Column, Line, Point},
    term::{TermMode, cell::Flags},
    vte::ansi::Rgb,
};
use client::{DirtyFlags, Handle, Model, PaneView, Status};
use commands::{Entry, Mode, Palette, items, project_name};
use geometry::{Direction, DividerPlace, Rect, neighbor};
use gpui_kit::{
    App, AppContext as _, Bounds, Context, Div, FocusHandle, Focusable as _, FontStyle, FontWeight,
    Hsla, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PathPromptOptions, Pixels, Point as GpuiPoint, Render, SharedString, Size, StrikethroughStyle,
    Task, TaskExt as _, TextAlign, TextRun, TitlebarOptions, UnderlineStyle, Window, WindowOptions,
    canvas, div, fill, font,
    prelude::{InteractiveElement as _, ParentElement as _, Styled as _},
    px, rgb,
};
use keymap::{Action, Keymap};
use keys::{Key, is_paste, key_bytes, paste_bytes};
use trm_proto::{AgentStatus, ProjectId, SplitAxis, TabId};

const DAEMON_PATH_VAR: &str = "TRM_WSL_DAEMON";
/// A socket other than the default one, to run a development daemon beside the daily one.
const SOCKET_VAR: &str = "TRM_WSL_SOCKET";
const KEYBINDINGS_PATH_VAR: &str = "TRM_KEYBINDINGS";
const FONT_FAMILY: &str = "Cascadia Mono";
const FONT_SIZE: f32 = 15.0;
pub(crate) const LINE_HEIGHT: f32 = 19.0;
/// Space between a pane's border and its text.
pub(crate) const PANE_PADDING: f32 = 6.0;
pub(crate) const PANE_BORDER: f32 = 1.0;
pub(crate) const PANE_HEADER_HEIGHT: f32 = 22.0;
const STATUS_HEIGHT: f32 = 24.0;
pub(crate) const TAB_BAR_HEIGHT: f32 = 32.0;
const PALETTE_WIDTH: f32 = 560.0;
const PALETTE_ROW_HEIGHT: f32 = 28.0;
const PALETTE_MAX_ROWS: usize = 10;
const INITIAL_COLS: u16 = 100;
const INITIAL_ROWS: u16 = 30;
pub(crate) const MIN_COLS: u16 = 10;
pub(crate) const MIN_ROWS: u16 = 3;
/// How often the view asks the daemon what changed behind its back.
const SYNC_EVERY: Duration = Duration::from_secs(3);
/// Debounce before persisting side-dock layout changes globally.
const LAYOUT_AUTOSAVE_DELAY: Duration = Duration::from_millis(400);

pub(crate) const BAR_COLOR: u32 = 0x202024;
pub(crate) const SIDEBAR_COLOR: u32 = 0x161618;
const PALETTE_COLOR: u32 = 0x26262b;
pub(crate) const TAB_ACTIVE_COLOR: u32 = 0x1d1d21;
pub(crate) const BORDER_COLOR: u32 = 0x2c2c32;
const FOCUS_COLOR: u32 = 0x3b82f6;
const UNFOCUSED_BORDER: u32 = 0x28282d;
pub(crate) const DIVIDER_COLOR: u32 = 0x2a2a30;
pub(crate) const TEXT_PRIMARY: u32 = 0xe4e4e7;
pub(crate) const TEXT_COLOR: u32 = 0x9ca3af;
/// Muted text meeting WCAG AA (>= 4.5:1) against dark zinc surfaces.
pub(crate) const TEXT_MUTED: u32 = 0x8e95a2;
pub(crate) const DANGER_COLOR: u32 = 0xdc2626;
const SELECTION_COLOR: Rgb = Rgb {
    r: 0x26,
    g: 0x4f,
    b: 0x78,
};

fn main() {
    let daemon_path = variable(DAEMON_PATH_VAR).unwrap_or_else(|| "trm-daemon".to_owned());
    let socket = variable(SOCKET_VAR);
    let (keymap, problems) = load_keymap();

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            gpui_kit::component::Theme::change(gpui_kit::component::ThemeMode::Dark, None, cx);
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
pub(crate) struct Drag {
    pub(crate) tab: TabId,
    pub(crate) divider: DividerPlace,
}

struct TerminalView {
    handle: Handle,
    daemons: daemons::DaemonManager,
    focus: FocusHandle,
    workbench: workbench::Workbench,
    keymap: Keymap,
    /// Problems found in the keybindings file, shown until the first successful action.
    keymap_problems: Vec<String>,
    /// The command palette, while it is open.
    palette: Option<Palette>,
    /// Whether the Panels menu popover is open.
    panels_menu_open: bool,
    /// Whether the initial global workbench layout has been applied from the daemon.
    applied_global_layout: bool,
    /// Last side-dock layout JSON queued for debounced auto-save.
    pending_layout_save_json: Option<String>,
    /// Active debounce timer task for auto-saving the global workbench layout.
    layout_save_task: Option<Task<()>>,
    /// Active push-wakeup watcher bound to the currently selected daemon.
    _watch_task: Task<()>,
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
        let cfg_path = daemons::config_path();
        let (config, warning) = match cfg_path.as_deref() {
            Some(path) => daemons::load_from(path, &daemon_path, socket.as_deref()),
            None => (daemons::default_config(&daemon_path, socket.as_deref()), None),
        };
        let daemons =
            daemons::DaemonManager::start(config, cfg_path, warning, INITIAL_COLS, INITIAL_ROWS);
        let handle = daemons
            .active_handle()
            .unwrap_or_else(|| Handle::start(daemon_path, socket, INITIAL_COLS, INITIAL_ROWS));
        Self::new_with_daemons(handle, daemons, keymap, keymap_problems, window, cx)
    }

    #[cfg(test)]
    fn new_with_handle(
        handle: Handle,
        keymap: Keymap,
        keymap_problems: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let daemons = daemons::DaemonManager::single_for_test(handle.clone());
        Self::new_with_daemons(handle, daemons, keymap, keymap_problems, window, cx)
    }

    fn spawn_dirty_watcher(
        handle: Handle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                let dirty = handle.wait_dirty().await;
                let updated = this.update(cx, |view, cx| view.apply_dirty(dirty, cx));
                if updated.is_err() {
                    break;
                }
            }
        })
    }

    fn switch_to_daemon(&mut self, handle: Handle, window: &mut Window, cx: &mut Context<Self>) {
        self.handle = handle.clone();
        let daemon_name = self.daemons.active_name();
        daemons::log_event(&format!(
            "switch active daemon id={} name={daemon_name:?}",
            self.daemons.active_id()
        ));
        self._watch_task = Self::spawn_dirty_watcher(handle.clone(), window, cx);
        self.workbench.set_handle(handle.clone(), cx);
        self.workbench.cron_global.update(cx, |panel, cx| {
            panel.set_daemon_name(Some(daemon_name));
            cx.notify();
        });
        handle.refresh();
        self.apply_dirty(DirtyFlags::ALL, cx);
    }

    fn new_with_daemons(
        handle: Handle,
        daemons: daemons::DaemonManager,
        keymap: Keymap,
        keymap_problems: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        if let Some(warning) = daemons.warning() {
            daemons::log_event(&format!("daemons config warning: {warning}"));
        }
        // Wake GPUI immediately when the active daemon mutates its model.
        let watch_task = Self::spawn_dirty_watcher(handle.clone(), window, cx);

        // Drain daemon switch requests immediately (zero polling delay / no stale ProjectId race).
        let switch_daemons = daemons.clone();
        cx.spawn_in(window, async move |this, cx| {
            loop {
                let (_, next_handle) = switch_daemons.wait_switch().await;
                let ok = this.update_in(cx, |view, window, cx| {
                    view.switch_to_daemon(next_handle, window, cx);
                });
                if ok.is_err() {
                    break;
                }
            }
        })
        .detach();

        // Background sync for out-of-band daemon changes across all connected daemons.
        let sync_daemons = daemons.clone();
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(SYNC_EVERY).await;
                for (_, h) in sync_daemons.all_handles() {
                    h.refresh();
                }
                let ok = this.update(cx, |view, cx| {
                    view.workbench.projects.update(cx, |_, cx| cx.notify());
                    view.workbench.daemons.update(cx, |_, cx| cx.notify());
                });
                if ok.is_err() {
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
        let mut workbench = workbench::create_workbench(
            handle.clone(),
            daemons.clone(),
            keymap.clone(),
            cell_width,
            window,
            cx,
        );
        let initial_daemon_name = daemons.active_name();
        workbench.cron_global.update(cx, |panel, _| {
            panel.set_daemon_name(Some(initial_daemon_name));
        });
        let centre_focus = workbench.centre.read(cx).focus_handle(cx);
        let centre_for_toggle = workbench.centre.clone();
        let toggle_sub = cx.subscribe_in(
            &workbench.dock_area,
            window,
            move |_, _, event: &gpui_kit::component::dock::DockToggleEvent, window, cx| {
                if !event.is_open() {
                    let focus = centre_for_toggle.read(cx).focus_handle(cx);
                    focus.focus(window, cx);
                }
            },
        );
        workbench.push_subscription(toggle_sub);
        let dock_observe_sub = cx.observe(&workbench.dock_area, |_, _, cx| cx.notify());
        workbench.push_subscription(dock_observe_sub);

        // Shortcuts are matched before GPUI sees the key: Tab never reaches `on_key_down`
        // because GPUI consumes it for focus traversal. Forward Tab and cursor arrows
        // directly to the shell when the terminal owns focus and no overlay/menu is open.
        let own_window = window.window_handle();
        let view = cx.entity();
        let tab_handle = handle.clone();
        let tab_focus = focus.clone();
        let menu_centre = workbench.centre.clone();
        cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() != own_window {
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
            // ToggleFullscreen works anywhere in the window (terminal, side panels, overlays).
            if bound == Some(Action::ToggleFullscreen) {
                view.update(cx, |this, cx| this.run(Action::ToggleFullscreen, window, cx));
                cx.stop_propagation();
                return;
            }
            if !(tab_focus.is_focused(window) || centre_focus.is_focused(window)) {
                return;
            }
            // While the palette is open it owns the keyboard; only its own shortcut works.
            let palette_open = view.read(cx).palette.is_some();
            // So does the question before closing a tab, which no shortcut may skip.
            if tab_handle.read(asks_to_close) {
                return;
            }
            if let Some(action) = bound.filter(|a| !palette_open || *a == Action::Palette) {
                view.update(cx, |this, cx| this.run(action, window, cx));
                cx.stop_propagation();
                return;
            }
            if palette_open || menu_centre.read(cx).has_menu_open() {
                return;
            }
            let forward = (keystroke.key == "tab" && !modifiers.control)
                || matches!(keystroke.key.as_str(), "up" | "down" | "left" | "right");
            if forward {
                let key = Key {
                    name: &keystroke.key,
                    text: None,
                    control: modifiers.control,
                    alt: modifiers.alt,
                    shift: modifiers.shift,
                };
                let target = tab_handle.read(|m| {
                    let id = m.focused?;
                    let mode = m.panes.get(&id)?.term.mode();
                    let app_cursor = mode.contains(TermMode::APP_CURSOR);
                    let kitty_keyboard = mode.intersects(TermMode::KITTY_KEYBOARD_PROTOCOL);
                    Some((id, app_cursor, kitty_keyboard))
                });
                if let Some((session, app_cursor, kitty_keyboard)) = target
                    && let Some(bytes) = key_bytes(&key, app_cursor, kitty_keyboard)
                {
                    tab_handle.clear_selection(session);
                    tab_handle.send_input(session, bytes);
                    cx.stop_propagation();
                }
            }
        })
        .detach();

        Self {
            handle,
            daemons,
            focus,
            workbench,
            keymap,
            keymap_problems,
            palette: None,
            panels_menu_open: false,
            applied_global_layout: false,
            pending_layout_save_json: None,
            layout_save_task: None,
            _watch_task: watch_task,
        }
    }

    /// Notifies only the cached workbench panel(s) affected by `dirty`. On `PtyOutput`,
    /// only `CentrePanel` is invalidated, leaving `TerminalView` and all other docked panels
    /// untouched.
    fn apply_dirty(&mut self, dirty: DirtyFlags, cx: &mut Context<Self>) {
        if dirty.contains(DirtyFlags::TERMINAL) {
            self.workbench.centre.update(cx, |_, cx| cx.notify());
        }
        if dirty.contains(DirtyFlags::PROJECTS) {
            self.workbench.projects.update(cx, |_, cx| cx.notify());
        }
        if dirty.contains(DirtyFlags::AGENTS) {
            self.workbench.agents.update(cx, |_, cx| cx.notify());
        }
        if dirty.contains(DirtyFlags::FILES) {
            self.workbench.files.update(cx, |_, cx| cx.notify());
        }
        if dirty.contains(DirtyFlags::GIT) {
            self.workbench.git.update(cx, |_, cx| cx.notify());
        }
        if dirty.contains(DirtyFlags::CRON) {
            self.workbench.cron_project.update(cx, |_, cx| cx.notify());
            self.workbench.cron_global.update(cx, |_, cx| cx.notify());
        }
        if dirty.contains(DirtyFlags::PROCESSES) {
            self.workbench.processes.update(cx, |_, cx| cx.notify());
        }
        if dirty.contains(DirtyFlags::SETTINGS) {
            self.workbench.settings.update(cx, |_, cx| cx.notify());
        }
        if dirty.contains(DirtyFlags::CHROME) {
            cx.notify();
        }
    }

    fn run(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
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
            Action::FocusLeft => self.move_focus(Direction::Left, cx),
            Action::FocusRight => self.move_focus(Direction::Right, cx),
            Action::FocusUp => self.move_focus(Direction::Up, cx),
            Action::FocusDown => self.move_focus(Direction::Down, cx),
            Action::ToggleCron => workbench::toggle_panel_by_name(
                &self.workbench,
                workbench::catalogue::CRON_PROJECT_PANEL_NAME,
                window,
                cx,
            ),
            Action::ToggleFiles => workbench::toggle_panel_by_name(
                &self.workbench,
                workbench::catalogue::FILES_PANEL_NAME,
                window,
                cx,
            ),
            Action::ToggleGit => workbench::toggle_panel_by_name(
                &self.workbench,
                workbench::catalogue::GIT_PANEL_NAME,
                window,
                cx,
            ),
            Action::ToggleProcesses => workbench::toggle_panel_by_name(
                &self.workbench,
                workbench::catalogue::PROCESSES_PANEL_NAME,
                window,
                cx,
            ),
            Action::ToggleFullscreen => window.toggle_fullscreen(),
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
    fn on_palette_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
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
                        Entry::SetTimezone => {
                            let current =
                                self.handle.read(|m| m.timezone.clone()).unwrap_or_default();
                            palette.ask_for_timezone(&current);
                        }
                        entry => {
                            keep = false;
                            self.run_entry(entry, window, cx);
                        }
                    }
                }
            }
            ("enter", Mode::SetTimezone) => {
                keep = false;
                self.handle.set_timezone(palette.query.trim().to_owned());
                workbench::open_or_focus_panel(
                    &self.workbench,
                    workbench::catalogue::CRON_PROJECT_PANEL_NAME,
                    window,
                    cx,
                );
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

    fn run_entry(&mut self, entry: Entry, window: &mut Window, cx: &mut Context<Self>) {
        match entry {
            Entry::Action(action) => self.run(action, window, cx),
            Entry::ShowPanel(panel_name) => {
                workbench::open_or_focus_panel(&self.workbench, panel_name, window, cx);
            }
            Entry::SwitchProject(project) => self.handle.select_project(project),
            Entry::NewCronJob => {
                let project = self.handle.read(|m| m.active_project());
                if let Some(project) = project {
                    workbench::open_or_focus_panel(
                        &self.workbench,
                        workbench::catalogue::CRON_PROJECT_PANEL_NAME,
                        window,
                        cx,
                    );
                    self.workbench
                        .cron_project
                        .update(cx, |panel, cx| panel.open_new_job_form(Some(project), cx));
                } else {
                    workbench::open_or_focus_panel(
                        &self.workbench,
                        workbench::catalogue::CRON_GLOBAL_PANEL_NAME,
                        window,
                        cx,
                    );
                    self.workbench
                        .cron_global
                        .update(cx, |panel, cx| panel.open_new_job_form(None, cx));
                }
            }
            Entry::NewProject | Entry::SetTimezone => {}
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

    fn move_focus(&self, direction: Direction, cx: &App) {
        let Some(from) = self.handle.read(|m| m.focused) else {
            return;
        };
        let placed = self.workbench.centre.read(cx).placed_panes();
        if let Some(target) = neighbor(placed, from, direction) {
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

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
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
        if self.on_palette_key(event, window, cx) {
            cx.stop_propagation();
            return;
        }
        if self
            .workbench
            .centre
            .update(cx, |centre, cx| centre.on_menu_key(event, cx))
        {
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
            let mode = m.panes.get(&id)?.term.mode();
            let app_cursor = mode.contains(TermMode::APP_CURSOR);
            let kitty_keyboard = mode.intersects(TermMode::KITTY_KEYBOARD_PROTOCOL);
            Some((id, app_cursor, kitty_keyboard))
        });
        let Some((session, app_cursor, kitty_keyboard)) = target else {
            return;
        };
        if let Some(bytes) = key_bytes(&key, app_cursor, kitty_keyboard) {
            self.handle.clear_selection(session);
            self.handle.send_input(session, bytes);
            cx.stop_propagation();
        }
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.workbench.cron_form_request.take() {
            Some(workbench::cron_panel::CronFormRequest::SetTimezone) => {
                self.open_timezone_form();
            }
            None => {}
        }

        if let Some(action) = self.workbench.settings_action.take() {
            match action {
                workbench::settings_panel::SettingsAction::ResetToDefault => {
                    self.pending_layout_save_json = None;
                    self.layout_save_task = None;
                    self.handle.reset_workbench_layout();
                    workbench::reset_to_default_layout(&self.workbench, window, cx);
                    self.handle
                        .set_notice("Reset workbench layout to default.".to_owned());
                }
                workbench::settings_panel::SettingsAction::ChangeTimezone => {
                    self.open_timezone_form();
                }
            }
        }

        let (active_project, focused, status, notice, workbench_global) = self.handle.read(|m| {
            (
                m.active_project(),
                m.focused,
                m.status.clone(),
                m.notice.clone(),
                m.workbench_global.clone(),
            )
        });
        if let Some(proj) = active_project {
            self.handle.ensure_project_worktrees(proj);
        }
        if !self.applied_global_layout
            && let Some(saved_global) = workbench_global
        {
            self.applied_global_layout = true;
            if let Some(json) = saved_global {
                if let Err(err) = workbench::apply_saved_layout(&self.workbench, &json, window, cx)
                {
                    workbench::reset_to_default_layout(&self.workbench, window, cx);
                    self.handle.set_notice(format!(
                        "Saved workbench layout could not be loaded ({err}); using default."
                    ));
                }
            } else {
                workbench::reset_to_default_layout(&self.workbench, window, cx);
            }
        }
        if self.applied_global_layout
            && let Ok(current_json) = workbench::dump_side_docks_json(&self.workbench, cx)
        {
            let differs_from_saved = self
                .workbench
                .last_saved_layout_json
                .borrow()
                .as_deref()
                != Some(current_json.as_str());
            if differs_from_saved {
                if self.pending_layout_save_json.as_deref() != Some(current_json.as_str()) {
                    self.pending_layout_save_json = Some(current_json);
                    self.layout_save_task = Some(cx.spawn_in(window, async move |this, cx| {
                        cx.background_executor().timer(LAYOUT_AUTOSAVE_DELAY).await;
                        let _ = this.update(cx, |view, cx| {
                            view.pending_layout_save_json = None;
                            view.layout_save_task = None;
                            if let Ok(json) = workbench::dump_side_docks_json(&view.workbench, cx)
                                && view
                                    .workbench
                                    .last_saved_layout_json
                                    .borrow()
                                    .as_deref()
                                    != Some(json.as_str())
                            {
                                *view.workbench.last_saved_layout_json.borrow_mut() =
                                    Some(json.clone());
                                view.handle.save_workbench_layout(json);
                            }
                        });
                    }));
                }
            } else {
                self.pending_layout_save_json = None;
                self.layout_save_task = None;
            }
        }
        let message = status_text(&status, notice.as_deref(), &self.keymap_problems);

        let git_visible = workbench::is_panel_visible(
            &self.workbench.dock_area,
            workbench::catalogue::GIT_PANEL_NAME,
            cx,
        );
        self.handle.watch_git(if git_visible {
            active_project.map(|p| (p, focused))
        } else {
            None
        });
        let processes_visible = workbench::is_panel_visible(
            &self.workbench.dock_area,
            workbench::catalogue::PROCESSES_PANEL_NAME,
            cx,
        );
        self.handle.watch_processes(processes_visible);
        let overlay = self.palette_overlay();
        let question = self.closing_question(cx);
        let panels_menu = self.panels_menu_overlay(cx);

        div()
            .id("terminal")
            .key_context("Terminal")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.on_key(event, window, cx);
            }))
            // On the whole window, so a selection goes on when the pointer leaves its pane.
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, cx| {
                this.workbench
                    .centre
                    .update(cx, |centre, cx| centre.on_select_drag(event, cx));
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _window, cx| {
                    this.workbench
                        .centre
                        .update(cx, |centre, cx| centre.end_selection(cx));
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _window, cx| {
                    this.workbench
                        .centre
                        .update(cx, |centre, cx| centre.end_selection(cx));
                }),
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
                    .min_h(px(0.0))
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .h_full()
                            .child(self.workbench.dock_area.clone()),
                    ),
            )
            .child(self.status_bar(&message, cx))
            .children(panels_menu)
            .children(overlay)
            .children(question)
    }
}

impl TerminalView {
    fn panels_menu_overlay(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.panels_menu_open {
            return None;
        }
        let entries = workbench::catalogue::panels_menu_entries(workbench::catalogue::PANEL_CATALOGUE);
        let rows: Vec<Div> = entries
            .into_iter()
            .map(|entry| {
                let open = workbench::is_panel_open(&self.workbench.dock_area, entry.panel_name, cx);
                let name = entry.panel_name;
                div()
                    .flex_none()
                    .h(px(30.0))
                    .px(px(10.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .hover(|d| d.bg(rgb(TAB_ACTIVE_COLOR)))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .text_size(px(12.0))
                            .text_color(rgb(TEXT_PRIMARY))
                            .cursor_pointer()
                            .child(if open { "●" } else { "○" })
                            .child(entry.title)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                    cx.stop_propagation();
                                    workbench::open_or_focus_panel(&this.workbench, name, window, cx);
                                    this.panels_menu_open = false;
                                    cx.notify();
                                }),
                            ),
                    )
                    .children(open.then(|| {
                        div()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(3.0))
                            .text_size(px(11.0))
                            .text_color(rgb(TEXT_COLOR))
                            .hover(|d| d.bg(rgb(DIVIDER_COLOR)).text_color(rgb(0xffffff)))
                            .cursor_pointer()
                            .child("Close")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                    cx.stop_propagation();
                                    workbench::close_panel(&this.workbench, name, window, cx);
                                    this.panels_menu_open = false;
                                    cx.notify();
                                }),
                            )
                    }))
            })
            .collect();

        Some(
            div()
                .absolute()
                .bottom(px(STATUS_HEIGHT + 4.0))
                .right(px(8.0))
                .w(px(220.0))
                .py(px(4.0))
                .bg(rgb(PALETTE_COLOR))
                .border_1()
                .border_color(rgb(BORDER_COLOR))
                .rounded(px(4.0))
                .flex()
                .flex_col()
                .children(rows),
        )
    }

    fn status_bar(&self, (text, color): &(String, u32), cx: &mut Context<Self>) -> Div {
        div()
            .flex_none()
            .h(px(STATUS_HEIGHT))
            .px(px(PANE_PADDING + 2.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .bg(rgb(BAR_COLOR))
            .text_size(px(12.0))
            .child(div().text_color(rgb(*color)).child(text.clone()))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(3.0))
                            .text_color(rgb(TEXT_COLOR))
                            .hover(|d| d.bg(rgb(DIVIDER_COLOR)).text_color(rgb(TEXT_PRIMARY)))
                            .cursor_pointer()
                            .child("Panels")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                    this.panels_menu_open = !this.panels_menu_open;
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(3.0))
                            .text_color(rgb(TEXT_COLOR))
                            .hover(|d| d.bg(rgb(DIVIDER_COLOR)).text_color(rgb(TEXT_PRIMARY)))
                            .cursor_pointer()
                            .child("Settings")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                                    workbench::open_or_focus_panel(
                                        &this.workbench,
                                        workbench::catalogue::SETTINGS_PANEL_NAME,
                                        window,
                                        cx,
                                    );
                                    this.panels_menu_open = false;
                                    cx.notify();
                                }),
                            ),
                    ),
            )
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

pub(crate) fn pick_project_folder_with_handle(handle: Handle, cx: &mut App) {
    let rx = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some("Select project folder".into()),
    });
    let distro = env::var("WSL_DISTRO_NAME").ok();
    cx.spawn(async move |_cx| {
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

pub(crate) fn status_dot(status: AgentStatus) -> Div {
    div()
        .flex_none()
        .size(px(8.0))
        .rounded_full()
        .bg(rgb(status_color(status)))
}

/// A box at `rect`, positioned absolutely inside the pane area.
pub(crate) fn absolute_box(rect: Rect) -> Div {
    div()
        .absolute()
        .left(px(rect.x))
        .top(px(rect.y))
        .w(px(rect.w))
        .h(px(rect.h))
}

pub(crate) fn pane_box(rect: Rect, focused: bool) -> Div {
    absolute_box(rect)
        .overflow_hidden()
        .border(px(PANE_BORDER))
        .border_color(rgb(if focused {
            FOCUS_COLOR
        } else {
            UNFOCUSED_BORDER
        }))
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

enum CellKind {
    /// Normal batched text run (pure ASCII without combining marks).
    Text,
    /// Single non-ASCII cell (emoji, braille, arrows, symbols) isolated to its exact cell box so
    /// fallback font advance widths never shift subsequent columns.
    Isolated,
    /// Block Element (U+2580..=U+259F) drawn as exact cell-aligned quads.
    Block(blocks::Block),
    /// Box Drawing (U+2500..=U+257F) drawn as exact 16x16 cell-aligned quads.
    BoxDrawing(&'static [[u8; 4]]),
}

pub(crate) struct Run {
    col: usize,
    look: Look,
    text: String,
    cells: usize,
    kind: CellKind,
}

pub(crate) fn capture_grid(pane: &PaneView, focused: bool) -> Vec<Vec<Run>> {
    let term = &pane.term;
    let colors = term.colors();
    let grid = term.grid();
    let content = term.renderable_content();
    let (cursor, selection, display_offset) =
        (content.cursor.point, content.selection, content.display_offset);
    let show_cursor = focused && term.mode().contains(TermMode::SHOW_CURSOR);
    let (cols, rows) = (usize::from(pane.cols), usize::from(pane.rows));

    (0..rows)
        .map(|row| {
            let line = Line(row as i32) - display_offset;
            let cursor_col = (show_cursor && cursor.line == line).then_some(cursor.column.0);
            // Skip trailing default-background blank cells to avoid allocating empty runs.
            let mut end_col = cols;
            while end_col > 0 {
                let col = end_col - 1;
                let point = Point::new(line, Column(col));
                if cursor_col == Some(col) || selection.is_some_and(|range| range.contains(point)) {
                    break;
                }
                let cell = &grid[point];
                if cell.c != ' '
                    || cell.zerowidth().is_some()
                    || cell.flags.intersects(
                        Flags::INVERSE
                            | Flags::ALL_UNDERLINES
                            | Flags::STRIKEOUT
                            | Flags::WIDE_CHAR
                            | Flags::WIDE_CHAR_SPACER,
                    )
                    || palette::resolve(cell.bg, colors) != palette::BACKGROUND
                {
                    break;
                }
                end_col -= 1;
            }
            if end_col == 0 {
                return Vec::new();
            }

            let mut runs: Vec<Run> = Vec::new();
            for col in 0..end_col {
                let point = Point::new(line, Column(col));
                let cell = &grid[point];
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    continue;
                }
                let mut foreground = palette::resolve(cell.fg, colors);
                let mut background = palette::resolve(cell.bg, colors);
                if cell.flags.intersects(Flags::INVERSE) != (cursor_col == Some(col)) {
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
                let kind = if let Some(b) = blocks::block(cell.c) {
                    CellKind::Block(b)
                } else if let Some(rects) = blocks::box_drawing(cell.c) {
                    CellKind::BoxDrawing(rects)
                } else if !cell.c.is_ascii() || cell.zerowidth().is_some() {
                    CellKind::Isolated
                } else {
                    CellKind::Text
                };
                match runs.last_mut() {
                    Some(run)
                        if matches!(kind, CellKind::Text)
                            && matches!(run.kind, CellKind::Text)
                            && run.look == look =>
                    {
                        push_cell(run, cell, width);
                    }
                    _ => {
                        let mut run = Run {
                            col,
                            look,
                            text: String::new(),
                            cells: 0,
                            kind,
                        };
                        push_cell(&mut run, cell, width);
                        runs.push(run);
                    }
                }
            }
            runs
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

fn build_text_run(base_font: &gpui_kit::Font, look: Look, len: usize) -> TextRun {
    let fg = to_color(look.foreground);
    let mut run_font = base_font.clone();
    if look.bold {
        run_font.weight = FontWeight::BOLD;
    }
    if look.italic {
        run_font.style = FontStyle::Italic;
    }
    TextRun {
        len,
        font: run_font,
        color: fg,
        background_color: None,
        underline: look.underline.then_some(UnderlineStyle {
            thickness: px(1.0),
            color: Some(fg),
            wavy: false,
        }),
        strikethrough: look.strikeout.then_some(StrikethroughStyle {
            thickness: px(1.0),
            color: Some(fg),
        }),
    }
}

pub(crate) fn grid_canvas(rows: Vec<Vec<Run>>, cell_width: Pixels) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, cx| {
            let base_font = font(FONT_FAMILY);
            let font_size = px(FONT_SIZE);
            let line_height = px(LINE_HEIGHT);
            let mut seg_text = String::new();
            let mut seg_runs: Vec<TextRun> = Vec::new();
            let mut seg_start_col: Option<usize> = None;

            let flush_segment = |seg_text: &mut String,
                                 seg_runs: &mut Vec<TextRun>,
                                 seg_start_col: &mut Option<usize>,
                                 y: Pixels,
                                 window: &mut Window,
                                 cx: &mut App| {
                let Some(start_col) = seg_start_col.take() else {
                    return;
                };
                if seg_runs.is_empty() {
                    seg_text.clear();
                    return;
                }
                let x = bounds.origin.x + cell_width * start_col as f32;
                let text = std::mem::take(seg_text);
                let shaped = window.text_system().shape_line(
                    SharedString::from(text),
                    font_size,
                    seg_runs,
                    None,
                );
                let _ = shaped.paint(
                    GpuiPoint::new(x, y),
                    line_height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
                seg_runs.clear();
            };

            for (row_idx, runs) in rows.into_iter().enumerate() {
                if runs.is_empty() {
                    continue;
                }
                let y = bounds.origin.y + px(row_idx as f32 * LINE_HEIGHT);
                for run in runs {
                    let x = bounds.origin.x + cell_width * run.col as f32;
                    let run_w = cell_width * run.cells as f32;
                    let look = run.look;

                    if look.background != palette::BACKGROUND {
                        window.paint_quad(fill(
                            Bounds::new(GpuiPoint::new(x, y), Size::new(run_w, line_height)),
                            to_color(look.background),
                        ));
                    }

                    match run.kind {
                        CellKind::Block(block) => {
                            flush_segment(
                                &mut seg_text,
                                &mut seg_runs,
                                &mut seg_start_col,
                                y,
                                window,
                                cx,
                            );
                            paint_quad_cell(
                                x,
                                y,
                                block.rects,
                                8,
                                block.coverage,
                                look,
                                cell_width,
                                window,
                            );
                        }
                        CellKind::BoxDrawing(rects) => {
                            flush_segment(
                                &mut seg_text,
                                &mut seg_runs,
                                &mut seg_start_col,
                                y,
                                window,
                                cx,
                            );
                            paint_quad_cell(x, y, rects, 16, 100, look, cell_width, window);
                        }
                        CellKind::Isolated => {
                            flush_segment(
                                &mut seg_text,
                                &mut seg_runs,
                                &mut seg_start_col,
                                y,
                                window,
                                cx,
                            );
                            if !look.underline
                                && !look.strikeout
                                && run.text.bytes().all(|b| b == b' ')
                            {
                                continue;
                            }
                            let text_run = build_text_run(&base_font, look, run.text.len());
                            let shaped = window.text_system().shape_line(
                                SharedString::from(run.text),
                                font_size,
                                &[text_run],
                                None,
                            );
                            let _ = shaped.paint(
                                GpuiPoint::new(x, y),
                                line_height,
                                TextAlign::Left,
                                None,
                                window,
                                cx,
                            );
                        }
                        CellKind::Text => {
                            let blank = !look.underline
                                && !look.strikeout
                                && run.text.bytes().all(|b| b == b' ');
                            if seg_start_col.is_none() {
                                if blank {
                                    continue;
                                }
                                seg_start_col = Some(run.col);
                            }
                            let text_run = build_text_run(&base_font, look, run.text.len());
                            seg_text.push_str(&run.text);
                            seg_runs.push(text_run);
                        }
                    }
                }
                flush_segment(
                    &mut seg_text,
                    &mut seg_runs,
                    &mut seg_start_col,
                    y,
                    window,
                    cx,
                );
            }
        },
    )
    .size_full()
}

#[allow(clippy::too_many_arguments)]
fn paint_quad_cell(
    cell_x: Pixels,
    cell_y: Pixels,
    rects: &'static [[u8; 4]],
    grid_units: u8,
    coverage: u8,
    look: Look,
    cell_width: Pixels,
    window: &mut Window,
) {
    let ink = if coverage >= 100 {
        look.foreground
    } else {
        blend(look.foreground, look.background, coverage)
    };
    let ink_color = to_color(ink);
    let step_x = cell_width / f32::from(grid_units);
    let step_y = px(LINE_HEIGHT / f32::from(grid_units));
    for &[x0, y0, x1, y1] in rects {
        let left = step_x * f32::from(x0);
        let top = step_y * f32::from(y0);
        let w = if x1 >= grid_units {
            cell_width - left
        } else {
            step_x * f32::from(x1 - x0)
        };
        let h = if y1 >= grid_units {
            px(LINE_HEIGHT) - top
        } else {
            step_y * f32::from(y1 - y0)
        };
        window.paint_quad(fill(
            Bounds::new(GpuiPoint::new(cell_x + left, cell_y + top), Size::new(w, h)),
            ink_color,
        ));
    }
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

#[cfg(test)]
mod gpui_tests {
    use gpui_kit::TestAppContext;

    use super::*;

    #[gpui_kit::test]
    fn f11_toggles_fullscreen_across_panels_without_stealing_modified_f11(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            gpui_kit::component::Theme::change(
                gpui_kit::component::ThemeMode::Dark,
                None,
                cx,
            );
        });

        let (view, window_cx) = cx.add_window_view(|window, cx| {
            TerminalView::new_with_handle(
                Handle::disconnected_for_test(),
                Keymap::defaults(),
                Vec::new(),
                window,
                cx,
            )
        });
        window_cx.run_until_parked();

        window_cx.update(|window, _| {
            assert!(!window.is_fullscreen());
        });

        window_cx.simulate_keystrokes("f11");
        window_cx.update(|window, _| {
            assert!(window.is_fullscreen());
        });

        // Pressing F11 while focus is in a side panel still toggles fullscreen.
        window_cx.update(|window, cx| {
            view.read(cx)
                .workbench
                .projects
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        });
        window_cx.simulate_keystrokes("f11");
        window_cx.update(|window, _| {
            assert!(!window.is_fullscreen());
        });

        // Modified F11 (e.g. Shift+F11) must not trigger ToggleFullscreen.
        window_cx.simulate_keystrokes("shift-f11");
        window_cx.update(|window, _| {
            assert!(!window.is_fullscreen());
        });
    }

    #[test]
    fn capture_grid_renders_scrollback_when_scrolled_up() {
        use alacritty_terminal::{grid::Scroll, vte::ansi::Processor};
        use trm_proto::{PaneInfo, SessionId, TabId};

        let mut pane = client::PaneView::for_test(
            PaneInfo {
                id: SessionId(1),
                tab: TabId(1),
                name: "test".to_owned(),
                running: true,
                pinned_cells: None,
            },
            80,
            24,
        );
        let mut processor: Processor = Processor::default();
        for i in 0..30 {
            processor.advance(&mut pane.term, format!("line {i:02}\r\n").as_bytes());
        }
        pane.term.scroll_display(Scroll::Delta(4));
        let rows = capture_grid(&pane, false);
        let first_line: String = rows[0].iter().map(|run| run.text.as_str()).collect();
        assert!(
            first_line.starts_with("line 03"),
            "expected scrollback line 03 at top row, got {first_line:?}"
        );
    }
}
