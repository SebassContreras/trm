//! trm-ui: a native window showing the live workspace of `trm-daemon` (running in WSL):
//! tabs, split panes and one shell per pane.

// A release build opened from a shortcut must not bring a console window with it.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod askpass;
mod blocks;
mod changes;
mod client;
mod closing;
mod command_runs;
mod commands;
mod cron;
mod daemons;
mod files;
mod geometry;
mod icons;
mod keymap;
mod keys;
mod palette;
mod processes_panel;
mod schedule;
mod snippets;
mod theme;
mod transport;
mod usage;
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
use closing::CloseTarget;
use commands::{Entry, Prompt, items, project_name};
use geometry::{Direction, DividerPlace, Rect, neighbor};
use gpui_kit::{
    Anchor, App, AppContext as _, Bounds, ClipboardItem, Context, Div, Entity, FocusHandle, Focusable as _,
    FontStyle, FontWeight, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point as GpuiPoint, Render, SharedString,
    Size, StrikethroughStyle, Subscription, Task, TaskExt as _, TextAlign, TextRun,
    TitlebarOptions, UnderlineStyle, Window, WindowOptions,
    assets::IconName,
    canvas,
    component::{
        ActiveTheme as _, FocusTrapElement as _, Icon, Theme, WindowExt as _,
        button::ButtonVariants as _,
        command::{Command, CommandItem, CommandState},
        input::{Input, InputEvent, InputState},
        kbd::Kbd,
        menu::{DropdownMenu as _, PopupMenuItem},
        status_bar::StatusBar,
    },
    div, fill, font,
    prelude::{ParentElement as _, Styled as _},
    px, relative, rgb,
};
use keymap::{Action, Keymap};
use keys::{Key, is_paste, key_bytes};
use theme::{FOCUS_COLOR, UNFOCUSED_BORDER};
use trm_proto::{ProjectId, SplitAxis, TabId};
use workbench::{
    catalogue::{PANEL_CATALOGUE, panels_menu_entries},
    controls::{button_row, keep_control_keys, notice, text_button},
    usage_meter::UsageMeter,
};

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
const INITIAL_COLS: u16 = 100;
const INITIAL_ROWS: u16 = 30;
pub(crate) const MIN_COLS: u16 = 10;
pub(crate) const MIN_ROWS: u16 = 3;
/// How often the view asks the daemon what changed behind its back.
const SYNC_EVERY: Duration = Duration::from_secs(3);
/// Debounce before persisting side-dock layout changes globally.
const LAYOUT_AUTOSAVE_DELAY: Duration = Duration::from_millis(400);

const SELECTION_COLOR: Rgb = Rgb {
    r: 0x26,
    g: 0x4f,
    b: 0x78,
};

fn main() {
    if let Some(code) = askpass::answer_ssh() {
        std::process::exit(code);
    }
    let daemon_path = variable(DAEMON_PATH_VAR).unwrap_or_else(|| "trm-daemon".to_owned());
    let socket = variable(SOCKET_VAR);
    let (keymap, problems) = load_keymap();

    gpui_kit::application()
        .with_assets(icons::AppAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            theme::install(cx);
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

/// The box over the window that takes the keyboard until it is answered or closed.
enum Palette {
    Commands(Entity<CommandState>),
    Prompt {
        asks: Prompt,
        answer: Entity<InputState>,
        _answer_events: Subscription,
    },
}

struct TerminalView {
    handle: Handle,
    daemons: daemons::DaemonManager,
    focus: FocusHandle,
    workbench: workbench::Workbench,
    usage_meter: Entity<UsageMeter>,
    keymap: Keymap,
    /// Problems found in the keybindings file, shown until the first successful action.
    keymap_problems: Vec<String>,
    /// The command palette, while it is open.
    palette: Option<Palette>,
    /// Has the keyboard while the user is asked before closing a tab.
    question_focus: FocusHandle,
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
        let passwords = daemons::load_passwords(&config, cx);
        let daemons = daemons::DaemonManager::start(
            config,
            passwords,
            cfg_path,
            warning,
            INITIAL_COLS,
            INITIAL_ROWS,
        );
        let handle = daemons
            .active_handle()
            .unwrap_or_else(|| Handle::start(daemon_path, socket, INITIAL_COLS, INITIAL_ROWS));
        let snippets = snippets::SnippetStores::load_default();
        Self::new_with_daemons(handle, daemons, snippets, keymap, keymap_problems, window, cx)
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
        let snippets = snippets::SnippetStores::in_memory();
        Self::new_with_daemons(handle, daemons, snippets, keymap, keymap_problems, window, cx)
    }

    fn spawn_dirty_watcher(
        handle: Handle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                let dirty = handle.wait_dirty().await;
                let updated = this.update(cx, |view, cx| {
                    if let Some(text) = handle.take_copied() {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                    view.apply_dirty(dirty, cx);
                });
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
        // What its programs copied while another daemon was shown is out of date.
        let _ = handle.take_copied();
        self._watch_task = Self::spawn_dirty_watcher(handle.clone(), window, cx);
        self.workbench.set_handle(handle.clone(), cx);
        self.usage_meter
            .update(cx, |meter, cx| meter.set_handle(handle.clone(), cx));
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
        snippets: snippets::SnippetStores,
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
            snippets,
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
        let tab_focus = focus.clone();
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
            // While the palette is open it owns the keyboard; only its own shortcut works.
            let palette_open = view.read(cx).palette.is_some();
            if palette_open && keystroke.key == "escape" {
                view.update(cx, |this, cx| this.close_palette(window, cx));
                cx.stop_propagation();
                return;
            }
            if !(palette_open || tab_focus.is_focused(window) || centre_focus.is_focused(window)) {
                return;
            }
            // The user may have switched to another daemon since the window opened.
            let handle = view.read(cx).handle.clone();
            // So does the question before closing a tab, which no shortcut may skip.
            if handle.read(asks_to_close) {
                return;
            }
            if let Some(action) = bound.filter(|a| !palette_open || *a == Action::Palette) {
                view.update(cx, |this, cx| this.run(action, window, cx));
                cx.stop_propagation();
                return;
            }
            if palette_open {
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
                let target = handle.read(|m| {
                    let id = m.focused?;
                    let mode = m.panes.get(&id)?.term.mode();
                    let app_cursor = mode.contains(TermMode::APP_CURSOR);
                    let kitty_keyboard = mode.intersects(TermMode::KITTY_KEYBOARD_PROTOCOL);
                    Some((id, app_cursor, kitty_keyboard))
                });
                if let Some((session, app_cursor, kitty_keyboard)) = target
                    && let Some(bytes) = key_bytes(&key, app_cursor, kitty_keyboard)
                {
                    handle.clear_selection(session);
                    handle.send_input(session, bytes);
                    cx.stop_propagation();
                }
            }
        })
        .detach();

        let usage_meter = cx.new(|_| UsageMeter::new(handle.clone()));
        Self {
            handle,
            daemons,
            focus,
            workbench,
            usage_meter,
            keymap,
            keymap_problems,
            palette: None,
            question_focus: cx.focus_handle(),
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
            self.workbench.prompts.update(cx, |_, cx| cx.notify());
        }
        if dirty.contains(DirtyFlags::AGENTS) || dirty.contains(DirtyFlags::COMMANDS) {
            self.workbench.commands.update(cx, |_, cx| cx.notify());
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
        if dirty.contains(DirtyFlags::USAGE) {
            self.usage_meter.update(cx, |_, cx| cx.notify());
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
            Action::FocusLeft => self.move_focus(Direction::Left, window, cx),
            Action::FocusRight => self.move_focus(Direction::Right, window, cx),
            Action::FocusUp => self.move_focus(Direction::Up, window, cx),
            Action::FocusDown => self.move_focus(Direction::Down, window, cx),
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
                if self.palette.is_some() {
                    self.close_palette(window, cx);
                } else {
                    let state = cx.new(|cx| CommandState::new(window, cx));
                    state.update(cx, |state, cx| state.focus(window, cx));
                    self.palette = Some(Palette::Commands(state));
                }
            }
        }
        cx.notify();
    }

    /// Asks for a text, starting from `current`.
    fn open_prompt(
        &mut self,
        asks: Prompt,
        current: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let placeholder = match asks {
            Prompt::NewProject => "/home/you/code/app",
            Prompt::SetTimezone => "Europe/Madrid",
        };
        let answer = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .default_value(current)
        });
        let events = cx.subscribe_in(
            &answer,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.answer_prompt(window, cx);
                }
            },
        );
        answer.update(cx, |answer, cx| answer.focus(window, cx));
        self.palette = Some(Palette::Prompt {
            asks,
            answer,
            _answer_events: events,
        });
        cx.notify();
    }

    fn open_timezone_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.handle.read(|m| m.timezone.clone()).unwrap_or_default();
        self.open_prompt(Prompt::SetTimezone, current, window, cx);
    }

    /// Closes the palette and gives the keyboard back to the terminal.
    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette = None;
        self.focus_terminal(window, cx);
        cx.notify();
    }

    fn focus_terminal(&self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.workbench.centre.read(cx).focus_handle(cx);
        focus.focus(window, cx);
    }

    fn answer_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Palette::Prompt { asks, answer, .. }) = &self.palette else {
            return;
        };
        let asks = *asks;
        let answer = answer.read(cx).value().trim().to_owned();
        self.close_palette(window, cx);
        match asks {
            Prompt::SetTimezone => {
                self.handle.set_timezone(answer);
                workbench::open_or_focus_panel(
                    &self.workbench,
                    workbench::catalogue::CRON_PROJECT_PANEL_NAME,
                    window,
                    cx,
                );
            }
            Prompt::NewProject => match project_name(&answer) {
                Some(name) => self.handle.new_project(name, answer),
                None => self
                    .keymap_problems
                    .push("a project needs a folder, like /home/you/code/app".to_owned()),
            },
        }
    }

    /// The projects as the palette lists them.
    fn project_choices(&self) -> Vec<(ProjectId, String)> {
        self.handle
            .read(|m| m.projects.iter().map(|p| (p.id, p.name.clone())).collect())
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
                        .update(cx, |panel, cx| panel.open_new_job_form(Some(project), window, cx));
                } else {
                    workbench::open_or_focus_panel(
                        &self.workbench,
                        workbench::catalogue::CRON_GLOBAL_PANEL_NAME,
                        window,
                        cx,
                    );
                    self.workbench
                        .cron_global
                        .update(cx, |panel, cx| panel.open_new_job_form(None, window, cx));
                }
            }
            Entry::NewProject => {
                self.open_prompt(Prompt::NewProject, String::new(), window, cx);
            }
            Entry::SetTimezone => self.open_timezone_prompt(window, cx),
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

    fn move_focus(&self, direction: Direction, window: &Window, cx: &App) {
        let Some(from) = self.handle.read(|m| m.focused) else {
            return;
        };
        let placed = self.workbench.centre.read(cx).placed_panes();
        if let Some(target) = neighbor(placed, from, direction) {
            self.handle.focus(target);
            if window.is_window_active() {
                self.handle.acknowledge_agent(target);
            }
        }
    }

    fn paste(&self, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        let _ = self.handle.write_to_focused(&text);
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
        // Keys bubble up from every docked panel. The ones typed in a text field are its own:
        // left alone here, the platform inserts their text.
        if window.has_focused_input(cx) {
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
            if window.is_window_active() {
                self.handle.acknowledge_agent(session);
            }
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
                self.open_timezone_prompt(window, cx);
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
                    self.open_timezone_prompt(window, cx);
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
        let (message, message_color) = status_text(
            &status,
            notice.as_deref(),
            &self.keymap_problems,
            cx.theme(),
        );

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
        let palette = self.render_palette(cx);
        let question = self.render_closing_question(window, cx);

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
            .child(self.render_status_bar(message, message_color, cx))
            .children(palette)
            .children(question)
    }
}

impl TerminalView {
    fn render_status_bar(&self, text: String, color: Hsla, cx: &mut Context<Self>) -> Div {
        let view = cx.weak_entity();
        let panels = text_button("panels-menu", "Panels")
            .ghost()
            .h(px(20.0))
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |menu, window, cx| {
                let Some(opened) = view.upgrade() else {
                    return menu;
                };
                let entries = panels_menu_entries(PANEL_CATALOGUE);
                let dock = &opened.read(cx).workbench.dock_area;
                let open: Vec<_> = entries
                    .iter()
                    .filter(|e| workbench::is_panel_open(dock, e.panel_name, cx))
                    .map(|e| (e.panel_name, e.title))
                    .collect();
                let owner = view.clone();
                let item = move |name: &'static str,
                            title: &'static str,
                            act: fn(&workbench::Workbench, &str, &mut Window, &mut App)| {
                    let view = owner.clone();
                    PopupMenuItem::new(title).on_click(move |_, window, cx| {
                        _ = view.update(cx, |this, cx| {
                            act(&this.workbench, name, window, cx);
                            cx.notify();
                        });
                    })
                };
                let menu = entries.iter().fold(menu, |menu, e| {
                    let is_open = open.iter().any(|(name, _)| *name == e.panel_name);
                    menu.item(
                        item(e.panel_name, e.title, workbench::open_or_focus_panel)
                            .checked(is_open),
                    )
                });
                if open.is_empty() {
                    return menu;
                }
                let closers: Vec<_> = open
                    .into_iter()
                    .map(|(name, title)| (name, title, item.clone()))
                    .collect();
                menu.separator()
                    .submenu("Close panel", window, cx, move |menu, _, _| {
                        closers.iter().fold(menu, |menu, (name, title, item)| {
                            menu.item(item(name, title, workbench::close_panel))
                        })
                    })
            });
        let settings = text_button("open-settings", "Settings")
            .icon(Icon::new(IconName::Settings))
            .ghost()
            .h(px(20.0))
            .on_click(cx.listener(|this, _, window, cx| {
                workbench::open_or_focus_panel(
                    &this.workbench,
                    workbench::catalogue::SETTINGS_PANEL_NAME,
                    window,
                    cx,
                );
                cx.notify();
            }));
        let own_focus = self.focus.clone();
        div()
            .flex_none()
            .on_key_down(move |_, window, cx| keep_control_keys(&own_focus, window, cx))
            .child(
                StatusBar::new()
                    .h(px(STATUS_HEIGHT))
                    .py(px(0.0))
                    .left(div().truncate().text_color(color).child(text))
                    .right(self.usage_meter.clone())
                    .right(panels)
                    .right(settings),
            )
    }

    /// The question before closing a tab or pane where something is running. The model asks it, so it
    /// is not a kit dialog, which the view would have to open and close in step with the model.
    fn render_closing_question(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<Div> {
        let asked = self.handle.read(|m| {
            let closing = m.closing.as_ref()?;
            let (what, name) = match closing.target {
                CloseTarget::Tab(tab) => {
                    ("tab", &m.tabs.iter().find(|t| t.id == tab)?.title)
                }
                CloseTarget::Pane(session) => ("pane", &m.panes.get(&session)?.info.name),
            };
            Some((what, name.clone(), closing.losses.clone()?))
        });
        let has_keyboard = self.question_focus.contains_focused(window, cx);
        let Some((what, name, losses)) = asked else {
            if has_keyboard {
                self.focus_terminal(window, cx);
            }
            return None;
        };
        if !has_keyboard {
            self.question_focus.focus(window, cx);
        }
        let theme = cx.theme();
        let button = |id: &'static str, label: String, close: bool| {
            text_button(id, label).on_click(cx.listener(move |this, _, _, cx| {
                this.handle.answer_closing(close);
                cx.notify();
            }))
        };
        let card = overlay_card(cx)
            .p(px(16.0))
            .gap(px(12.0))
            .text_sm()
            .child(format!("Close the {what} \u{201c}{name}\u{201d}?"))
            .child(
                div()
                    .text_color(theme.muted_foreground)
                    .child(format!("This ends {losses}.")),
            )
            .child(
                button_row()
                    .child(button("closing-cancel", "Cancel (Esc)".to_owned(), false))
                    .child(button("closing-confirm", format!("Close {what} (Enter)"), true).danger()),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    // On a button, Enter presses that button.
                    "enter" if this.question_focus.is_focused(window) => {
                        this.handle.answer_closing(true);
                    }
                    "escape" => this.handle.answer_closing(false),
                    _ => {}
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .focus_trap("closing-question", &self.question_focus);
        Some(overlay().child(card))
    }

    /// The palette box, when it is open. A click outside closes it.
    fn render_palette(&self, cx: &mut Context<Self>) -> Option<Div> {
        let card = match self.palette.as_ref()? {
            Palette::Commands(state) => {
                let list = items(&self.keymap, &self.project_choices());
                let entries: Vec<Entry> = list.iter().map(|item| item.entry).collect();
                let view = cx.weak_entity();
                overlay_card(cx).child(
                    Command::new(state)
                        .bordered(false)
                        .placeholder("Type a command")
                        .empty(|_, _, cx| notice("No matching commands", cx))
                        .items(list.into_iter().map(|item| {
                            let label = SharedString::from(item.label);
                            let shortcut = item.shortcut.map(SharedString::from);
                            CommandItem::new().label(label.clone()).child(move |_, _| {
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .truncate()
                                            .child(label.clone()),
                                    )
                                    .children(shortcut.clone().map(Kbd::label))
                            })
                        }))
                        .on_confirm(move |index, window, cx| {
                            let Some(entry) = entries.get(index.row).copied() else {
                                return;
                            };
                            _ = view.update(cx, |this, cx| {
                                this.close_palette(window, cx);
                                this.run_entry(entry, window, cx);
                                cx.notify();
                            });
                        }),
                )
            }
            Palette::Prompt { asks, answer, .. } => {
                let (title, hint, accept) = match asks {
                    Prompt::NewProject => (
                        "New project",
                        "Its folder, as a WSL path.",
                        "Create project",
                    ),
                    Prompt::SetTimezone => (
                        "Schedule time zone",
                        "An IANA name, like Europe/Madrid, America/New_York or UTC.",
                        "Set time zone",
                    ),
                };
                overlay_card(cx)
                    .p(px(16.0))
                    .gap(px(12.0))
                    .text_sm()
                    .child(title)
                    .child(Input::new(answer).aria_label(title))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(hint),
                    )
                    .child(
                        button_row()
                            .child(text_button("prompt-cancel", "Cancel").on_click(
                                cx.listener(|this, _, window, cx| this.close_palette(window, cx)),
                            ))
                            .child(text_button("prompt-accept", accept).primary().on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.answer_prompt(window, cx);
                                }),
                            )),
                    )
            }
        };
        let own_focus = self.focus.clone();
        Some(
            overlay()
                .on_key_down(move |_, window, cx| keep_control_keys(&own_focus, window, cx))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        this.close_palette(window, cx);
                    }),
                )
                .child(card.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())),
        )
    }
}

/// Whether the user is being asked before a tab is closed.
fn asks_to_close(model: &Model) -> bool {
    model.closing.as_ref().is_some_and(|c| c.losses.is_some())
}

/// Covers the window, so that nothing behind takes a click.
fn overlay() -> Div {
    div()
        .absolute()
        .inset_0()
        .occlude()
        .pt(px(70.0))
        .flex()
        .justify_center()
        .items_start()
}

fn overlay_card(cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .w(px(PALETTE_WIDTH))
        .max_w(relative(0.9))
        .flex()
        .flex_col()
        .bg(theme.popover)
        .text_color(theme.popover_foreground)
        .border_1()
        .border_color(theme.input)
        .rounded(theme.radius)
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

fn status_text(
    status: &Status,
    notice: Option<&str>,
    keymap_problems: &[String],
    theme: &Theme,
) -> (String, Hsla) {
    match status {
        Status::Connecting => (
            "connecting to trm-daemon…".to_owned(),
            theme.muted_foreground,
        ),
        Status::Failed(message) => (message.clone(), theme.danger),
        Status::Connected => {
            if let Some(problem) = keymap_problems.first() {
                (format!("keybindings: {problem}"), theme.warning)
            } else if let Some(notice) = notice {
                (notice.to_owned(), theme.warning)
            } else {
                ("connected".to_owned(), theme.muted_foreground)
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
                                GpuiPoint::new(x, y),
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
                            paint_quad_cell(
                                GpuiPoint::new(x, y),
                                rects,
                                16,
                                100,
                                look,
                                cell_width,
                                window,
                            );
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

fn paint_quad_cell(
    origin: GpuiPoint<Pixels>,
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
            Bounds::new(GpuiPoint::new(origin.x + left, origin.y + top), Size::new(w, h)),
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
    use gpui_kit::{
        ElementId, Entity, Modifiers, ScrollDelta, ScrollEvent, TestAppContext, VisualTestContext,
        component::Root,
        test::TestWindowExt as _,
    };
    use trm_proto::{
        AgentKind, AgentUsage, ClientMessage, Layout, PaneInfo, ServerMessage, SessionId, TabInfo,
        UsageGroup, UsageWindow, UsageWindowKind,
    };

    use super::*;
    use crate::client::TestDaemon;

    /// Gives `daemon` a tab with one focused pane.
    fn add_pane(daemon: &TestDaemon) {
        let pane = SessionId(1);
        let tab = TabId(1);
        daemon.answer(ServerMessage::PaneCreated {
            pane: PaneInfo {
                id: pane,
                tab,
                name: "shell".to_owned(),
                running: true,
                pinned_cells: None,
            },
            tab: TabInfo {
                id: tab,
                project: ProjectId(1),
                title: "tab".to_owned(),
                layout: Some(Layout::Pane(pane)),
            },
        });
    }

    /// The app in a window, connected to `daemon` with a focused pane.
    fn open_app<'a>(
        daemon: &TestDaemon,
        cx: &'a mut TestAppContext,
    ) -> (Entity<TerminalView>, &'a mut VisualTestContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            theme::install(cx);
        });
        add_pane(daemon);
        let handle = daemon.handle();
        let mut opened = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                TerminalView::new_with_handle(handle, Keymap::defaults(), Vec::new(), window, cx)
            });
            opened = Some(view.clone());
            Root::new(view, window, cx)
        });
        cx.run_until_parked();
        let Some(view) = opened else {
            panic!("the window was not built");
        };
        (view, cx)
    }

    /// What reached the shell since the last call.
    fn typed_into_shell(daemon: &TestDaemon) -> String {
        let mut bytes = Vec::new();
        while let Some(request) = daemon.next_request() {
            if let ClientMessage::PtyInput { data, .. } = request {
                bytes.extend(data);
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[gpui_kit::test]
    fn a_program_that_tracks_the_mouse_keeps_its_selection_while_scrolling(
        cx: &mut TestAppContext,
    ) {
        let daemon = TestDaemon::new();
        let (view, cx) = open_app(&daemon, cx);
        let pane = SessionId(1);
        cx.update(|window, cx| window.render_frame(cx));
        let origin = cx.update(|_, cx| view.read(cx).workbench.centre.read(cx).text_origin(pane));
        let Some(origin) = origin else {
            panic!("the pane is not shown");
        };
        let cell_width = cx.update(|_, cx| view.read(cx).workbench.centre.read(cx).cell_width());
        let at = |col: f32, row: f32| {
            GpuiPoint::new(
                origin.x + cell_width * (col + 0.25),
                origin.y + px(LINE_HEIGHT * (row + 0.5)),
            )
        };
        let clipboard = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
        };
        let none = Modifiers::default();
        let left = MouseButton::Left;

        daemon.print(pane, b"\x1b[?1049h\x1b[?1002h\x1b[?1006hhello");
        cx.run_until_parked();
        typed_into_shell(&daemon);

        // The wheel turns in the middle of the drag, and the program is told everything.
        cx.simulate_mouse_down(at(2.0, 1.0), left, none);
        cx.simulate_mouse_move(at(4.0, 3.0), left, none);
        cx.simulate_mouse_move(at(4.1, 3.0), left, none);
        cx.simulate_event(ScrollEvent {
            position: at(4.0, 3.0),
            delta: ScrollDelta::Lines(GpuiPoint::new(0.0, 1.0)),
            ..Default::default()
        });
        cx.simulate_mouse_move(at(5.0, 3.0), left, none);
        cx.simulate_mouse_up(at(5.0, 3.0), left, none);
        assert_eq!(
            typed_into_shell(&daemon),
            "\x1b[<0;3;2M\x1b[<32;5;4M\x1b[<64;5;4M\x1b[<32;6;4M\x1b[<0;6;4m"
        );
        assert_eq!(clipboard(cx), None);

        // It then copies the text itself.
        daemon.print(pane, b"\x1b]52;c;aG9sYQ==\x07");
        cx.run_until_parked();
        assert_eq!(clipboard(cx).as_deref(), Some("hola"));

        // The header is ours, not the program's.
        cx.simulate_mouse_down(origin - GpuiPoint::new(px(-4.0), px(12.0)), left, none);
        cx.simulate_mouse_up(origin - GpuiPoint::new(px(-4.0), px(12.0)), left, none);
        assert_eq!(typed_into_shell(&daemon), "");

        // Shift selects in the pane without telling the program.
        cx.simulate_mouse_down(at(0.0, 0.0), left, Modifiers::shift());
        cx.simulate_mouse_move(at(4.0, 0.0), left, Modifiers::shift());
        cx.simulate_mouse_up(at(4.0, 0.0), left, Modifiers::shift());
        assert_eq!(typed_into_shell(&daemon), "");
        assert_eq!(clipboard(cx).as_deref(), Some("hell"));
    }

    #[gpui_kit::test]
    fn the_daemon_form_and_the_terminal_do_not_share_keys(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let (view, cx) = open_app(&daemon, cx);
        let focus_terminal = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                let centre = view.read(cx).workbench.centre.clone();
                centre.read(cx).focus_handle(cx).focus(window, cx);
            });
        };
        let click = |cx: &mut VisualTestContext, id: &'static str| {
            cx.update(|window, cx| {
                window.render_frame(cx);
                window.click(id, cx);
            });
            cx.run_until_parked();
        };
        let form_is_open = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                window.render_frame(cx);
                window.try_find("daemon-save").is_some()
            })
        };
        let entry = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| view.read(cx).daemons.entries().remove(0))
        };

        focus_terminal(cx);
        cx.simulate_input("ls");
        assert_eq!(typed_into_shell(&daemon), "ls");

        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                workbench::open_or_focus_panel(
                    &view.workbench,
                    workbench::catalogue::DAEMONS_PANEL_NAME,
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();

        // Typing, selecting, pasting and Enter belong to the field.
        click(cx, "edit");
        cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string(" 2".to_owned())));
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("Labx");
        cx.simulate_keystrokes("backspace ctrl-v enter");
        cx.run_until_parked();
        assert_eq!(entry(cx).name, "Lab 2");
        assert!(!form_is_open(cx));
        assert_eq!(typed_into_shell(&daemon), "");

        // Tab goes round the controls of the form, none of which leaks a key.
        click(cx, "edit");
        for key in ["tab", "shift-tab"] {
            for _ in 0..12 {
                cx.simulate_keystrokes(key);
                cx.simulate_input("z");
            }
        }
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!form_is_open(cx));
        assert_eq!(entry(cx).name, "Lab 2");
        assert_eq!(typed_into_shell(&daemon), "");

        // With the form open, the terminal still gets its own keys once it has the keyboard.
        click(cx, "edit");
        focus_terminal(cx);
        cx.simulate_input("pwd");
        cx.simulate_keystrokes("tab escape");
        assert_eq!(typed_into_shell(&daemon), "pwd\t\x1b");
        assert!(form_is_open(cx));
        assert_eq!(entry(cx).name, "Lab 2");
    }

    fn focus_terminal(view: &Entity<TerminalView>, cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            let centre = view.read(cx).workbench.centre.clone();
            centre.read(cx).focus_handle(cx).focus(window, cx);
        });
    }

    /// The requests since the last call other than those that only ask for news.
    fn commands(daemon: &TestDaemon) -> Vec<ClientMessage> {
        std::iter::from_fn(|| daemon.next_request())
            .filter(|request| {
                !matches!(
                    request,
                    ClientMessage::GitStatus { .. }
                        | ClientMessage::Resize { .. }
                        | ClientMessage::ListWorktrees { .. }
                )
            })
            .collect()
    }

    #[gpui_kit::test]
    fn after_switching_daemon_every_key_goes_to_the_new_one(cx: &mut TestAppContext) {
        let (first, second) = (TestDaemon::new(), TestDaemon::new());
        let (view, cx) = open_app(&first, cx);
        add_pane(&second);
        focus_terminal(&view, cx);
        cx.update(|window, cx| {
            view.update(cx, |view, cx| view.switch_to_daemon(second.handle(), window, cx));
        });
        cx.run_until_parked();
        typed_into_shell(&first);
        typed_into_shell(&second);

        cx.simulate_input("a");
        cx.simulate_keystrokes("tab up enter");
        assert_eq!(typed_into_shell(&first), "");
        assert_eq!(typed_into_shell(&second), "a\t\x1b[A\r");
    }

    #[gpui_kit::test]
    fn the_palette_has_its_own_keys_and_gives_them_back(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let (view, cx) = open_app(&daemon, cx);
        let is_open =
            |cx: &mut VisualTestContext| cx.update(|_, cx| view.read(cx).palette.is_some());
        focus_terminal(&view, cx);
        commands(&daemon);

        // Its shortcut opens and closes it, and Escape closes it even with something typed.
        cx.simulate_keystrokes("ctrl-shift-p");
        assert!(is_open(cx));
        cx.simulate_keystrokes("ctrl-shift-p");
        assert!(!is_open(cx));
        cx.simulate_keystrokes("ctrl-shift-p");
        cx.simulate_input("split");
        cx.simulate_keystrokes("ctrl-shift-t escape");
        assert!(!is_open(cx));
        assert_eq!(commands(&daemon), []);

        // Typing, pasting and the arrows choose a command, which Enter runs.
        cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("time zone".to_owned())));
        cx.simulate_keystrokes("ctrl-shift-p");
        cx.simulate_input("schedule ");
        cx.simulate_keystrokes("ctrl-v down up enter");
        cx.run_until_parked();
        assert!(is_open(cx));
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("Europe/Madrid");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(!is_open(cx));
        assert!(commands(&daemon).contains(&ClientMessage::SetTimezone {
            name: "Europe/Madrid".to_owned()
        }));

        focus_terminal(&view, cx);
        cx.simulate_keystrokes("ctrl-shift-p escape");
        cx.simulate_input("ls");
        assert_eq!(typed_into_shell(&daemon), "ls");
    }

    #[gpui_kit::test]
    fn a_tab_is_renamed_in_place_without_typing_into_the_shell(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let (view, cx) = open_app(&daemon, cx);
        let double_click_tab = |cx: &mut VisualTestContext| {
            let position = cx.update(|window, cx| {
                window.render_frame(cx);
                window
                    .within("terminal-tabs")
                    .find(0usize)
                    .bounds()
                    .center()
            });
            for click_count in [1, 2] {
                cx.simulate_event(MouseDownEvent {
                    position,
                    click_count,
                    button: MouseButton::Left,
                    ..Default::default()
                });
                cx.simulate_event(MouseUpEvent {
                    position,
                    click_count,
                    button: MouseButton::Left,
                    ..Default::default()
                });
            }
            cx.run_until_parked();
        };
        focus_terminal(&view, cx);

        double_click_tab(cx);
        commands(&daemon);
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("api server");
        cx.simulate_keystrokes("left right enter");
        cx.run_until_parked();
        assert_eq!(
            commands(&daemon),
            [ClientMessage::RenameTab {
                tab: TabId(1),
                title: "api server".to_owned()
            }]
        );

        double_click_tab(cx);
        commands(&daemon);
        cx.simulate_input("nope");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(commands(&daemon), []);

        // The keyboard is back in the terminal after either.
        cx.simulate_input("pwd");
        assert_eq!(typed_into_shell(&daemon), "pwd");
    }

    #[gpui_kit::test]
    fn menus_and_the_closing_question_keep_their_keys(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let (view, cx) = open_app(&daemon, cx);
        let click = |cx: &mut VisualTestContext, id: ElementId| {
            cx.update(|window, cx| {
                window.render_frame(cx);
                window.click(id, cx);
            });
            cx.run_until_parked();
        };
        focus_terminal(&view, cx);
        for menu in [ElementId::from(("pane-menu", 1u64)), "panels-menu".into()] {
            commands(&daemon);
            click(cx, menu);
            cx.simulate_input("rm");
            cx.simulate_keystrokes("down escape");
            cx.run_until_parked();
            assert_eq!(commands(&daemon), []);
            cx.simulate_input("ls");
            assert_eq!(typed_into_shell(&daemon), "ls");
        }

        for (keys, closes) in [("x escape", false), ("x enter", true)] {
            click(cx, ("tab-close", 1u64).into());
            daemon.answer(ServerMessage::TabActivity {
                tab: TabId(1),
                terminals: 1,
                processes: vec!["cargo".to_owned()],
            });
            view.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.render_frame(cx);
                assert!(window.try_find("closing-confirm").is_some());
            });
            commands(&daemon);
            cx.simulate_keystrokes(keys);
            cx.run_until_parked();
            let sent = commands(&daemon);
            assert_eq!(
                sent.contains(&ClientMessage::CloseTab { tab: TabId(1) }),
                closes
            );
            assert!(
                !sent
                    .iter()
                    .any(|m| matches!(m, ClientMessage::PtyInput { .. }))
            );
            if !closes {
                cx.simulate_input("ls");
                assert_eq!(typed_into_shell(&daemon), "ls");
            }
        }
    }

    #[gpui_kit::test]
    fn the_plan_limits_open_a_card_that_keeps_its_keys(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let (view, cx) = open_app(&daemon, cx);
        let shown = |cx: &mut VisualTestContext, id: &'static str| {
            cx.update(|window, cx| {
                window.render_frame(cx);
                window.try_find(id).is_some()
            })
        };
        assert!(!shown(cx, "usage-meter"));

        let now = jiff::Timestamp::now().as_second();
        let usage = |agent, group: &str, remaining_percent| AgentUsage {
            agent,
            groups: vec![UsageGroup {
                name: group.to_owned(),
                windows: vec![UsageWindow {
                    kind: UsageWindowKind::Week,
                    remaining_percent,
                    resets_at: Some(now + 3600),
                }],
            }],
            read_at: now,
        };
        daemon.answer(ServerMessage::AgentUsage {
            usage: vec![
                usage(AgentKind::Agy, "Gemini", 34),
                usage(AgentKind::Claude, "", 52),
            ],
        });
        view.update(cx, |view, cx| view.apply_dirty(DirtyFlags::USAGE, cx));
        cx.run_until_parked();
        assert!(shown(cx, "usage-meter"));
        assert!(!shown(cx, "usage-claude-0-Week"));

        focus_terminal(&view, cx);
        commands(&daemon);
        cx.update(|window, cx| window.click("usage-meter", cx));
        cx.run_until_parked();
        assert!(shown(cx, "usage-claude-0-Week"));
        assert!(shown(cx, "usage-agy-0-Week"));
        cx.simulate_input("rm");
        cx.simulate_keystrokes("enter escape");
        cx.run_until_parked();
        assert_eq!(commands(&daemon), []);
        assert!(!shown(cx, "usage-claude-0-Week"));
        cx.simulate_input("ls");
        assert_eq!(typed_into_shell(&daemon), "ls");
    }

    #[gpui_kit::test]
    fn prompts_panel_keeps_its_keys_and_writes_to_focused_pane(cx: &mut TestAppContext) {
        check_snippets_panel(workbench::catalogue::PROMPTS_PANEL_NAME, cx);
    }

    #[gpui_kit::test]
    fn commands_panel_keeps_its_keys_and_runs_in_the_background(cx: &mut TestAppContext) {
        check_snippets_panel(workbench::catalogue::COMMANDS_PANEL_NAME, cx);
    }

    fn check_snippets_panel(panel: &'static str, cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let (view, cx) = open_app(&daemon, cx);
        let click = |cx: &mut VisualTestContext, id: ElementId| {
            cx.update(|window, cx| {
                window.render_frame(cx);
                window.click(id, cx);
            });
            cx.run_until_parked();
        };

        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                workbench::open_or_focus_panel(&view.workbench, panel, window, cx);
            });
        });
        cx.run_until_parked();
        commands(&daemon);

        // Opening the form and typing in its fields must not leak keys to the terminal.
        click(cx, "snippets-empty-add".into());
        cx.simulate_input("Ship");
        cx.simulate_keystrokes("tab");
        cx.simulate_input("git push");
        cx.run_until_parked();
        click(cx, "snippets-form-save".into());
        assert_eq!(typed_into_shell(&daemon), "");

        let open_menu = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                window.render_frame(cx);
                window.right_click(("snippet", 1u64), cx);
            });
            cx.run_until_parked();
        };

        // With the menu open the keys are for the menu, and closing it returns them.
        focus_terminal(&view, cx);
        open_menu(cx);
        cx.simulate_input("rm");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(typed_into_shell(&daemon), "");
        cx.simulate_input("ls");
        assert_eq!(typed_into_shell(&daemon), "ls");

        // A command runs in the background and leaves the terminal and the keyboard alone.
        if panel == workbench::catalogue::COMMANDS_PANEL_NAME {
            click(cx, ("snippet", 1u64).into());
            let requests = commands(&daemon);
            assert!(
                matches!(&requests[..], [ClientMessage::RunCommand { command, .. }] if command == "git push"),
                "{requests:?}"
            );
            cx.simulate_input("ls");
            assert_eq!(typed_into_shell(&daemon), "ls");
            return;
        }

        // A click writes the text and presses Enter, and so does the first action.
        for from_menu in [false, true] {
            if from_menu {
                open_menu(cx);
                cx.simulate_keystrokes("down enter");
            } else {
                click(cx, ("snippet", 1u64).into());
            }
            cx.background_executor
                .advance_clock(workbench::snippets_panel::SUBMIT_DELAY);
            cx.run_until_parked();
            assert_eq!(typed_into_shell(&daemon), "git push\r");
        }

        // The second one copies it, and leaves the keyboard in the terminal.
        open_menu(cx);
        cx.simulate_keystrokes("down down enter");
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text())),
            Some("git push".to_owned())
        );
        cx.simulate_input("ls");
        assert_eq!(typed_into_shell(&daemon), "ls");

        // The third one only writes it, and what is typed next goes after it.
        open_menu(cx);
        cx.simulate_keystrokes("down down down enter");
        cx.background_executor
            .advance_clock(workbench::snippets_panel::SUBMIT_DELAY);
        cx.run_until_parked();
        assert_eq!(typed_into_shell(&daemon), "git push");
        cx.simulate_input(" -f");
        assert_eq!(typed_into_shell(&daemon), " -f");
    }

    #[gpui_kit::test]
    fn closing_a_split_pane_asks_only_if_something_runs_in_it(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let (view, cx) = open_app(&daemon, cx);
        let session = SessionId(2);
        daemon.answer(ServerMessage::PaneCreated {
            pane: PaneInfo {
                id: session,
                tab: TabId(1),
                name: "claude".to_owned(),
                running: true,
                pinned_cells: None,
            },
            tab: TabInfo {
                id: TabId(1),
                project: ProjectId(1),
                title: "tab".to_owned(),
                layout: Some(Layout::Split {
                    axis: trm_proto::SplitAxis::Horizontal,
                    ratio: 500,
                    first: Box::new(Layout::Pane(SessionId(1))),
                    second: Box::new(Layout::Pane(session)),
                }),
            },
        });
        focus_terminal(&view, cx);
        let close = ClientMessage::ClosePane { session };
        let mut press = |processes: &[&str], keys: &str| {
            commands(&daemon);
            cx.simulate_keystrokes("ctrl-shift-w");
            assert_eq!(commands(&daemon), [ClientMessage::InspectPane { session }]);
            daemon.answer(ServerMessage::PaneActivity {
                session,
                processes: processes.iter().map(|p| (*p).to_owned()).collect(),
            });
            view.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
            cx.simulate_keystrokes(keys);
            cx.run_until_parked();
            commands(&daemon)
        };
        assert_eq!(press(&["claude"], "escape"), []);
        assert_eq!(press(&["claude"], "enter"), std::slice::from_ref(&close));
        assert_eq!(press(&[], ""), [close]);
    }

    #[gpui_kit::test]
    fn f11_toggles_fullscreen_across_panels_without_stealing_modified_f11(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let (view, window_cx) = open_app(&daemon, cx);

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
