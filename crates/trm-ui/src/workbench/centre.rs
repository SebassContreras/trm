//! Centre panel of the workbench: hosts the terminal tab bar, split panes,
//! pane headers with swap/move menu, dividers, and footer launchers.

use std::{cell::Cell, collections::HashMap, rc::Rc};

use alacritty_terminal::selection::SelectionType;
use gpui_kit::{
    App, Bounds, ClipboardItem, Context, Div, EventEmitter, FocusHandle, Focusable, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Render,
    ScrollDelta, ScrollEvent, Size, Window,
    component::{
        ElementExt as _,
        dock::{BasePanel, Panel, PanelEvent},
    },
    div,
    prelude::{InteractiveElement as _, ParentElement as _, Styled as _},
    px, rgb,
};
use trm_proto::{
    Layout, MAX_TERMINAL_DIMENSION, MoveEdge, PaneGitInfo, ProjectId, SessionId, SplitAxis, TabId,
    WorktreeInfo,
};

use super::{
    catalogue::CENTRE_PANEL_NAME, git_strip::render_git_strip, layout_math::centre_pane_area,
};
use crate::{
    BAR_COLOR, BORDER_COLOR, DIVIDER_COLOR, Drag, FOCUS_COLOR, FONT_FAMILY,
    LINE_HEIGHT, MIN_COLS, MIN_ROWS, PANE_BORDER, PANE_HEADER_HEIGHT, PANE_PADDING, SIDEBAR_COLOR,
    TAB_ACTIVE_COLOR, TAB_BAR_HEIGHT, TEXT_COLOR, TEXT_MUTED, TEXT_PRIMARY, absolute_box,
    client::{Handle, ScrollModifiers, Status},
    geometry::{
        self, Direction, DividerPlace, GridSpot, PanePlace, PinMetrics, Rect, grid_spot,
        neighbor, ratio_for, with_ratio,
    },
    palette, pane_box,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneMenuAction {
    Swap(SessionId),
    MoveToEdge(MoveEdge),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneMenuItem {
    pub label: &'static str,
    pub action: PaneMenuAction,
}

struct PaneMenuState {
    pane: SessionId,
    selected: usize,
}

/// Builds the non-destructive swap/move menu items for `pane`.
#[cfg(test)]
pub fn pane_menu_items(pane: SessionId, placed_panes: &[PanePlace]) -> Vec<PaneMenuItem> {
    pane_menu_items_with_pins(pane, placed_panes, &HashMap::new())
}

/// Builds swap/move menu items for `pane`, excluding pinned panes (a pinned pane keeps a fixed
/// position and cannot be swapped or moved).
pub fn pane_menu_items_with_pins(
    pane: SessionId,
    placed_panes: &[PanePlace],
    pinned: &HashMap<SessionId, u16>,
) -> Vec<PaneMenuItem> {
    if pinned.contains_key(&pane) {
        return Vec::new();
    }
    let mut items = Vec::new();
    for (dir, label) in [
        (Direction::Left, "Swap with left"),
        (Direction::Right, "Swap with right"),
        (Direction::Up, "Swap with above"),
        (Direction::Down, "Swap with below"),
    ] {
        if let Some(target) = neighbor(placed_panes, pane, dir)
            && target != pane
            && !pinned.contains_key(&target)
        {
            items.push(PaneMenuItem {
                label,
                action: PaneMenuAction::Swap(target),
            });
        }
    }
    if placed_panes.len() > 1 {
        items.push(PaneMenuItem {
            label: "Move to bottom row",
            action: PaneMenuAction::MoveToEdge(MoveEdge::Bottom),
        });
        items.push(PaneMenuItem {
            label: "Move to right column",
            action: PaneMenuAction::MoveToEdge(MoveEdge::Right),
        });
    }
    items
}

fn sibling_is_pinned(layout: &Layout, target: SessionId, pinned: &HashMap<SessionId, u16>) -> bool {
    match layout {
        Layout::Pane(_) => false,
        Layout::Split { first, second, .. } => {
            match (first.as_ref(), second.as_ref()) {
                (Layout::Pane(a), Layout::Pane(b)) if *a == target => pinned.contains_key(b),
                (Layout::Pane(a), Layout::Pane(b)) if *b == target => pinned.contains_key(a),
                _ => sibling_is_pinned(first, target, pinned)
                    || sibling_is_pinned(second, target, pinned),
            }
        }
    }
}

struct TabRenameState {
    tab: TabId,
    text: String,
}

struct WorktreeCreateState {
    project: ProjectId,
    text: String,
}

pub struct CentrePanel {
    handle: Handle,
    focus: FocusHandle,
    cell_width: Pixels,
    drag: Option<Drag>,
    selecting: Option<SessionId>,
    pane_menu: Option<PaneMenuState>,
    renaming_tab: Option<TabRenameState>,
    worktree_menu_open: bool,
    creating_worktree: Option<WorktreeCreateState>,
    placed_panes: Vec<PanePlace>,
    placed_dividers: Vec<DividerPlace>,
    pane_area_bounds: Rc<Cell<Bounds<Pixels>>>,
    scroll_remainder: HashMap<SessionId, f32>,
}

impl CentrePanel {
    pub fn set_handle(&mut self, handle: Handle) {
        self.handle = handle;
        self.drag = None;
        self.selecting = None;
        self.pane_menu = None;
        self.renaming_tab = None;
        self.worktree_menu_open = false;
        self.creating_worktree = None;
        self.placed_panes.clear();
        self.placed_dividers.clear();
    }

    pub fn new(handle: Handle, cell_width: Pixels, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        Self {
            handle,
            focus,
            cell_width,
            drag: None,
            selecting: None,
            pane_menu: None,
            renaming_tab: None,
            worktree_menu_open: false,
            creating_worktree: None,
            placed_panes: Vec::new(),
            placed_dividers: Vec::new(),
            pane_area_bounds: Rc::new(Cell::new(Bounds::new(
                Point::default(),
                Size::new(px(900.0), px(600.0)),
            ))),
            scroll_remainder: HashMap::new(),
        }
    }

    pub fn placed_panes(&self) -> &[PanePlace] {
        &self.placed_panes
    }

    pub fn has_menu_open(&self) -> bool {
        self.pane_menu.is_some()
            || self.renaming_tab.is_some()
            || self.worktree_menu_open
            || self.creating_worktree.is_some()
    }

    /// Grid size that fits a pane of this pixel size (accounting for the pane header).
    fn fit(&self, rect: Rect) -> (u16, u16) {
        let inner_w = 2.0 * (PANE_PADDING + PANE_BORDER);
        let inner_h = inner_w + PANE_HEADER_HEIGHT;
        let cols = ((rect.w - inner_w) / f32::from(self.cell_width)).floor();
        let rows = ((rect.h - inner_h) / LINE_HEIGHT).floor();
        let clamp =
            |value: f32, min: u16| (value.max(0.0) as u16).clamp(min, MAX_TERMINAL_DIMENSION);
        (clamp(cols, MIN_COLS), clamp(rows, MIN_ROWS))
    }

    /// The character of `pane` under a window position.
    fn spot(&self, pane: SessionId, position: Point<Pixels>) -> Option<GridSpot> {
        let rect = self.placed_panes.iter().find(|p| p.id == pane)?.rect;
        let (cols, rows) = self
            .handle
            .read(|m| m.panes.get(&pane).map(|p| (p.cols, p.rows)))?;
        let inset = PANE_BORDER + PANE_PADDING;
        let origin = self.pane_area_bounds.get().origin;
        let pointer = (
            f32::from(position.x - origin.x) - rect.x - inset,
            f32::from(position.y - origin.y) - rect.y - inset - PANE_HEADER_HEIGHT,
        );
        let cell = (f32::from(self.cell_width), LINE_HEIGHT);
        Some(grid_spot(pointer, cell, cols, rows))
    }

    fn apply_menu_action(&mut self, pane: SessionId, action: PaneMenuAction) {
        let Some((tab, layout)) = self
            .handle
            .read(|m| Some((m.active_tab?, m.active_layout()?.clone())))
        else {
            return;
        };
        let next: Layout = match action {
            PaneMenuAction::Swap(target) => layout.swap(pane, target),
            PaneMenuAction::MoveToEdge(edge) => layout.move_to_edge(pane, edge),
        };
        self.handle.preview_layout(tab, next);
        self.handle.commit_layout(tab);
        self.pane_menu = None;
    }

    pub fn on_menu_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        if let Some(creating) = &mut self.creating_worktree {
            let keystroke = &event.keystroke;
            match keystroke.key.as_str() {
                "escape" => {
                    self.creating_worktree = None;
                    self.worktree_menu_open = false;
                }
                "enter" => {
                    let project = creating.project;
                    let name = creating.text.trim().to_owned();
                    self.creating_worktree = None;
                    self.worktree_menu_open = false;
                    if !name.is_empty() {
                        self.handle.create_worktree(project, name);
                    }
                }
                "backspace" => {
                    creating.text.pop();
                }
                _ => {
                    let plain = !(keystroke.modifiers.control || keystroke.modifiers.alt);
                    if let (true, Some(text)) = (plain, keystroke.key_char.as_deref()) {
                        for ch in text.chars() {
                            if !ch.is_control() {
                                creating.text.push(ch);
                            }
                        }
                    }
                }
            }
            cx.notify();
            return true;
        }
        if self.worktree_menu_open && event.keystroke.key.as_str() == "escape" {
            self.worktree_menu_open = false;
            cx.notify();
            return true;
        }
        if let Some(rename) = &mut self.renaming_tab {
            let keystroke = &event.keystroke;
            match keystroke.key.as_str() {
                "escape" => {
                    self.renaming_tab = None;
                }
                "enter" => {
                    let tab = rename.tab;
                    let text = rename.text.trim().to_owned();
                    self.renaming_tab = None;
                    if !text.is_empty() {
                        self.handle.rename_tab(tab, text);
                    }
                }
                "backspace" => {
                    rename.text.pop();
                }
                _ => {
                    let plain = !(keystroke.modifiers.control || keystroke.modifiers.alt);
                    if let (true, Some(text)) = (plain, keystroke.key_char.as_deref()) {
                        for ch in text.chars() {
                            if !ch.is_control() {
                                rename.text.push(ch);
                            }
                        }
                    }
                }
            }
            cx.notify();
            return true;
        }
        let Some(menu) = &mut self.pane_menu else {
            return false;
        };
        let pinned = self.handle.read(|m| {
            m.panes
                .iter()
                .filter_map(|(id, p)| p.info.pinned_cells.map(|c| (*id, c)))
                .collect::<HashMap<_, _>>()
        });
        let items = pane_menu_items_with_pins(menu.pane, &self.placed_panes, &pinned);
        match event.keystroke.key.as_str() {
            "escape" => {
                self.pane_menu = None;
                cx.notify();
                true
            }
            "up" => {
                if !items.is_empty() {
                    menu.selected = if menu.selected == 0 {
                        items.len() - 1
                    } else {
                        menu.selected - 1
                    };
                    cx.notify();
                }
                true
            }
            "down" => {
                if !items.is_empty() {
                    menu.selected = (menu.selected + 1) % items.len();
                    cx.notify();
                }
                true
            }
            "enter" => {
                let pane = menu.pane;
                if let Some(item) = items.get(menu.selected) {
                    let action = item.action;
                    self.apply_menu_action(pane, action);
                } else {
                    self.pane_menu = None;
                }
                cx.notify();
                true
            }
            _ => false,
        }
    }

    /// A click starts a selection: by character, by word (double) or by line (triple).
    fn on_pane_press(&mut self, pane: SessionId, event: &MouseDownEvent) {
        self.pane_menu = None;
        self.renaming_tab = None;
        self.worktree_menu_open = false;
        self.creating_worktree = None;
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

    pub fn on_select_drag(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(pane) = self.selecting else { return };
        if event.pressed_button != Some(MouseButton::Left) {
            return self.end_selection(cx);
        }
        if let Some(spot) = self.spot(pane, event.position) {
            self.handle.extend_selection(pane, spot);
        }
    }

    pub fn end_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(pane) = self.selecting.take()
            && let Some(text) = self.handle.finish_selection(pane)
        {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn on_pane_scroll(&mut self, pane: SessionId, event: &ScrollEvent, cx: &mut Context<Self>) {
        let raw_lines = match event.delta {
            ScrollDelta::Lines(delta) => delta.y,
            ScrollDelta::Pixels(delta) => f32::from(delta.y) / LINE_HEIGHT,
        };
        if !raw_lines.is_finite() || raw_lines == 0.0 {
            return;
        }
        let acc = self.scroll_remainder.entry(pane).or_insert(0.0);
        let total = *acc + raw_lines;
        let whole = total.trunc() as i32;
        *acc = total - (whole as f32);
        if whole == 0 {
            return;
        }
        let spot = self.spot(pane, event.position);
        let modifiers = ScrollModifiers {
            shift: event.modifiers.shift,
            alt: event.modifiers.alt,
            control: event.modifiers.control,
        };
        self.handle.scroll_pane(pane, whole, spot, modifiers);
        cx.notify();
    }

    fn on_divider_press(&mut self, index: usize, cx: &mut Context<Self>) {
        let (Some(divider), Some(tab)) = (
            self.placed_dividers.get(index).cloned(),
            self.handle.read(|m| m.active_tab),
        ) else {
            return;
        };
        if divider.locked {
            return;
        }
        self.drag = Some(Drag { tab, divider });
        cx.notify();
    }

    fn on_drag(&mut self, event: &MouseMoveEvent) {
        let Some(drag) = &self.drag else { return };
        if event.pressed_button != Some(MouseButton::Left) {
            return self.end_drag();
        }
        let origin = self.pane_area_bounds.get().origin;
        let pointer = (
            f32::from(event.position.x - origin.x),
            f32::from(event.position.y - origin.y),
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

    fn footer_launchers(
        &self,
        can_launch: bool,
        active_project: Option<ProjectId>,
        worktrees: &[WorktreeInfo],
        selected_wt_path: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Div {
        let launcher = |label: &'static str, cmd: Option<Vec<String>>| {
            let mut btn = div()
                .flex_none()
                .h(px(24.0))
                .px(px(10.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(rgb(BORDER_COLOR))
                .bg(rgb(if can_launch { BAR_COLOR } else { SIDEBAR_COLOR }))
                .flex()
                .items_center()
                .text_size(px(11.0))
                .text_color(rgb(if can_launch {
                    TEXT_PRIMARY
                } else {
                    TEXT_MUTED
                }))
                .child(format!("+ {label}"));
            if can_launch {
                let focus_handle = self.focus.clone();
                btn = btn
                    .hover(|d| d.bg(rgb(DIVIDER_COLOR)))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                            this.worktree_menu_open = false;
                            this.creating_worktree = None;
                            focus_handle.focus(window, cx);
                            this.handle.launch_bottom(cmd.clone());
                            cx.notify();
                        }),
                    );
            }
            btn
        };

        let selected_wt = selected_wt_path
            .and_then(|path| worktrees.iter().find(|wt| wt.path == path))
            .or_else(|| worktrees.first());
        let show_picker = active_project.is_some() && !worktrees.is_empty();
        let wt_picker = show_picker.then(|| {
            let project = active_project.unwrap_or(ProjectId(0));
            let is_secondary = selected_wt.is_some_and(|wt| !wt.is_main);
            let label = selected_wt.map_or("principal", |wt| wt.name.as_str());
            let focus_handle = self.focus.clone();
            div()
                .flex_none()
                .h(px(24.0))
                .px(px(9.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(rgb(if is_secondary { 0x6b5635 } else { BORDER_COLOR }))
                .bg(rgb(if is_secondary { 0x2b251b } else { BAR_COLOR }))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .font_family(FONT_FAMILY)
                .text_size(px(11.0))
                .text_color(rgb(if is_secondary { 0xf0c987 } else { TEXT_PRIMARY }))
                .hover(|d| d.bg(rgb(if is_secondary { 0x383022 } else { DIVIDER_COLOR })))
                .cursor_pointer()
                .child(format!("wt: {label}"))
                .child(div().text_color(rgb(TEXT_MUTED)).child("▾"))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        focus_handle.focus(window, cx);
                        this.pane_menu = None;
                        this.worktree_menu_open = !this.worktree_menu_open;
                        if this.worktree_menu_open {
                            this.handle.list_worktrees(project);
                        } else {
                            this.creating_worktree = None;
                        }
                        cx.notify();
                    }),
                )
        });

        let sep = show_picker.then(|| div().flex_none().w(px(1.0)).h(px(16.0)).bg(rgb(BORDER_COLOR)));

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
            .children(wt_picker)
            .children(sep)
            .child(launcher("claude", Some(vec!["claude".to_owned()])))
            .child(launcher(
                "agy",
                Some(vec!["agy".to_owned(), "--mode".to_owned(), "auto".to_owned()]),
            ))
            .child(launcher("opencode", Some(vec!["opencode".to_owned()])))
            .child(launcher("shell", None))
    }

    fn worktree_menu_overlay(
        &self,
        active_project: Option<ProjectId>,
        worktrees: &[WorktreeInfo],
        selected_wt_path: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !self.worktree_menu_open && self.creating_worktree.is_none() {
            return None;
        }
        let project = active_project?;
        let focus_handle = self.focus.clone();

        let rows: Vec<Div> = worktrees
            .iter()
            .map(|wt| {
                let is_selected = match selected_wt_path {
                    Some(p) => p == wt.path,
                    None => wt.is_main,
                };
                let target_path = if wt.is_main {
                    None
                } else {
                    Some(wt.path.clone())
                };
                let name_color = if wt.is_main { TEXT_PRIMARY } else { 0xf0c987 };
                let branch_label = wt.branch.as_deref().unwrap_or("(detached)").to_owned();
                let branch_color = if matches!(wt.branch.as_deref(), Some("main" | "master")) {
                    TEXT_MUTED
                } else {
                    0x93c5fd
                };
                div()
                    .flex_none()
                    .h(px(26.0))
                    .px(px(10.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .bg(rgb(if is_selected {
                        TAB_ACTIVE_COLOR
                    } else {
                        BAR_COLOR
                    }))
                    .hover(|d| d.bg(rgb(DIVIDER_COLOR)))
                    .cursor_pointer()
                    .font_family(FONT_FAMILY)
                    .text_size(px(11.0))
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(rgb(name_color))
                            .child(wt.name.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(10.0))
                            .text_color(rgb(branch_color))
                            .child(branch_label),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                            cx.stop_propagation();
                            this.handle
                                .set_launch_worktree(project, target_path.clone());
                            this.worktree_menu_open = false;
                            this.creating_worktree = None;
                            cx.notify();
                        }),
                    )
            })
            .collect();

        let create_row = if let Some(creating) = &self.creating_worktree {
            div()
                .flex_none()
                .px(px(10.0))
                .py(px(6.0))
                .border_t_1()
                .border_color(rgb(BORDER_COLOR))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(rgb(TEXT_MUTED))
                        .child("New branch / worktree name (Enter to create, Esc to cancel):"),
                )
                .child(
                    div()
                        .px(px(6.0))
                        .py(px(4.0))
                        .rounded(px(3.0))
                        .bg(rgb(SIDEBAR_COLOR))
                        .border_1()
                        .border_color(rgb(FOCUS_COLOR))
                        .font_family(FONT_FAMILY)
                        .text_size(px(11.0))
                        .text_color(rgb(TEXT_PRIMARY))
                        .flex()
                        .flex_row()
                        .items_center()
                        .child(if creating.text.is_empty() {
                            "feat/my-task".to_owned()
                        } else {
                            creating.text.clone()
                        })
                        .child(div().w(px(1.0)).h(px(12.0)).bg(rgb(FOCUS_COLOR))),
                )
        } else {
            div()
                .flex_none()
                .h(px(26.0))
                .px(px(10.0))
                .border_t_1()
                .border_color(rgb(BORDER_COLOR))
                .flex()
                .items_center()
                .text_size(px(11.0))
                .text_color(rgb(0x93c5fd))
                .hover(|d| d.bg(rgb(DIVIDER_COLOR)))
                .cursor_pointer()
                .child("+ New worktree…")
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        focus_handle.focus(window, cx);
                        this.creating_worktree = Some(WorktreeCreateState {
                            project,
                            text: String::new(),
                        });
                        cx.notify();
                    }),
                )
        };

        Some(
            div()
                .absolute()
                .bottom(px(36.0))
                .left(px(12.0))
                .w(px(276.0))
                .py(px(4.0))
                .bg(rgb(BAR_COLOR))
                .border_1()
                .border_color(rgb(BORDER_COLOR))
                .rounded(px(5.0))
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex_none()
                        .px(px(10.0))
                        .py(px(4.0))
                        .border_b_1()
                        .border_color(rgb(BORDER_COLOR))
                        .text_size(px(10.0))
                        .text_color(rgb(TEXT_MUTED))
                        .child("LAUNCH NEXT PANE IN WORKTREE"),
                )
                .children(rows)
                .child(create_row),
        )
    }
}

impl BasePanel for CentrePanel {
    fn panel_name(&self) -> &'static str {
        CENTRE_PANEL_NAME
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for CentrePanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Terminal"
    }

    fn title_bar(&self, _: &App) -> bool {
        false
    }
}

impl EventEmitter<PanelEvent> for CentrePanel {}

impl Focusable for CentrePanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for CentrePanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let measured = self.pane_area_bounds.get();
        let area = centre_pane_area(
            f32::from(measured.size.width),
            f32::from(measured.size.height),
        );

        let (layout, pinned_map) = self.handle.read(|m| {
            let layout = m.active_layout().cloned();
            let pinned: HashMap<SessionId, u16> = m
                .panes
                .iter()
                .filter_map(|(id, p)| p.info.pinned_cells.map(|c| (*id, c)))
                .collect();
            (layout, pinned)
        });
        let chrome_w = 2.0 * (PANE_PADDING + PANE_BORDER);
        let chrome_h = chrome_w + PANE_HEADER_HEIGHT;
        let metrics = PinMetrics {
            cell_width: f32::from(self.cell_width),
            line_height: LINE_HEIGHT,
            chrome_w,
            chrome_h,
            min_unpinned_w: f32::from(MIN_COLS) * f32::from(self.cell_width) + chrome_w,
            min_unpinned_h: f32::from(MIN_ROWS) * LINE_HEIGHT + chrome_h,
        };
        let (panes, dividers) = layout
            .as_ref()
            .map(|layout| geometry::place_with_pins(layout, area, &pinned_map, metrics))
            .unwrap_or_default();
        self.placed_panes = panes.clone();
        self.placed_dividers = dividers.clone();

        for place in &panes {
            let (cols, rows) = self.fit(place.rect);
            self.handle.resize(place.id, cols, rows);
        }

        let (focused, pane_git_map) = self
            .handle
            .read(|m| (m.focused, m.pane_git.clone()));
        let focus = self.focus.clone();
        let pane_elements: Vec<Div> = panes
            .iter()
            .map(|place| {
                let is_focused = focused == Some(place.id);
                let id = place.id;
                let pane_git: Option<&PaneGitInfo> = pane_git_map.get(&id);
                let (rows_data, display_offset) = self.handle.read(|m| {
                    m.panes
                        .get(&id)
                        .map(|pane| {
                            (
                                crate::capture_grid(pane, is_focused),
                                pane.term.grid().display_offset(),
                            )
                        })
                        .unwrap_or_default()
                });
                let menu_open = self.pane_menu.as_ref().is_some_and(|m| m.pane == id);
                let menu_selected = self.pane_menu.as_ref().map_or(0, |m| m.selected);

                let pinned_cells = pinned_map.get(&id).copied();
                let parent_axis = layout
                    .as_ref()
                    .and_then(|l| l.parent_slot(id))
                    .map(|(axis, _)| axis);
                let can_pin = pinned_cells.is_none()
                    && parent_axis.is_some()
                    && layout
                        .as_ref()
                        .is_some_and(|l| !sibling_is_pinned(l, id, &pinned_map));
                let (fit_cols, fit_rows) = self.fit(place.rect);
                let pin_button = (pinned_cells.is_some() || can_pin).then(|| {
                    let is_pinned = pinned_cells.is_some();
                    let label = match pinned_cells {
                        Some(cells) => format!("Pinned ({cells})"),
                        None => "Pin".to_owned(),
                    };
                    let next_cells = if is_pinned {
                        None
                    } else {
                        Some(match parent_axis {
                            Some(SplitAxis::Vertical) => fit_rows,
                            _ => fit_cols,
                        })
                    };
                    div()
                        .flex_none()
                        .px(px(6.0))
                        .h(px(18.0))
                        .rounded(px(3.0))
                        .border_1()
                        .border_color(rgb(if is_pinned {
                            FOCUS_COLOR
                        } else {
                            BORDER_COLOR
                        }))
                        .bg(rgb(if is_pinned {
                            TAB_ACTIVE_COLOR
                        } else {
                            SIDEBAR_COLOR
                        }))
                        .flex()
                        .items_center()
                        .text_size(px(10.0))
                        .text_color(rgb(if is_pinned {
                            TEXT_PRIMARY
                        } else {
                            TEXT_COLOR
                        }))
                        .hover(|d| d.bg(rgb(DIVIDER_COLOR)).text_color(rgb(TEXT_PRIMARY)))
                        .cursor_pointer()
                        .child(label)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                cx.stop_propagation();
                                this.handle.set_pane_pinned(id, next_cells);
                                cx.notify();
                            }),
                        )
                });

                let git_left = div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .flex()
                    .flex_row()
                    .items_center()
                    .children(pane_git.map(render_git_strip));

                let scroll_badge = (display_offset > 0).then(|| {
                    div()
                        .flex_none()
                        .px(px(6.0))
                        .h(px(18.0))
                        .rounded(px(3.0))
                        .border_1()
                        .border_color(rgb(BORDER_COLOR))
                        .bg(rgb(SIDEBAR_COLOR))
                        .flex()
                        .items_center()
                        .text_size(px(10.0))
                        .text_color(rgb(TEXT_PRIMARY))
                        .hover(|d| d.bg(rgb(DIVIDER_COLOR)))
                        .cursor_pointer()
                        .child(format!("↑ {display_offset}"))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                cx.stop_propagation();
                                this.handle.scroll_to_bottom(id);
                                cx.notify();
                            }),
                        )
                });

                let header = div()
                    .flex_none()
                    .h(px(PANE_HEADER_HEIGHT))
                    .px(px(8.0))
                    .bg(rgb(if is_focused {
                        TAB_ACTIVE_COLOR
                    } else {
                        SIDEBAR_COLOR
                    }))
                    .border_b_1()
                    .border_color(rgb(BORDER_COLOR))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(git_left)
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.0))
                            .children(scroll_badge)
                            .children(pin_button)
                            .child(
                                div()
                                    .flex_none()
                                    .px(px(6.0))
                                    .h(px(18.0))
                                    .rounded(px(3.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(12.0))
                                    .text_color(rgb(TEXT_COLOR))
                                    .hover(|d| d.bg(rgb(DIVIDER_COLOR)).text_color(rgb(TEXT_PRIMARY)))
                                    .cursor_pointer()
                                    .child("⋯")
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                            cx.stop_propagation();
                                            this.pane_menu = if this
                                                .pane_menu
                                                .as_ref()
                                                .is_some_and(|m| m.pane == id)
                                            {
                                                None
                                            } else {
                                                Some(PaneMenuState {
                                                    pane: id,
                                                    selected: 0,
                                                })
                                            };
                                            cx.notify();
                                        }),
                                    ),
                            ),
                    );

                let menu_overlay = menu_open.then(|| {
                    let items = pane_menu_items_with_pins(id, &panes, &pinned_map);
                    let rows: Vec<Div> = if items.is_empty() {
                        vec![
                            div()
                                .px(px(10.0))
                                .py(px(6.0))
                                .text_size(px(11.0))
                                .text_color(rgb(TEXT_COLOR))
                                .child("No split neighbours"),
                        ]
                    } else {
                        items
                            .into_iter()
                            .enumerate()
                            .map(|(ix, item)| {
                                let action = item.action;
                                let selected = ix == menu_selected;
                                div()
                                    .flex_none()
                                    .h(px(24.0))
                                    .px(px(10.0))
                                    .flex()
                                    .items_center()
                                    .text_size(px(11.0))
                                    .text_color(rgb(TEXT_PRIMARY))
                                    .bg(rgb(if selected {
                                        FOCUS_COLOR
                                    } else {
                                        BAR_COLOR
                                    }))
                                    .hover(|d| d.bg(rgb(TAB_ACTIVE_COLOR)))
                                    .cursor_pointer()
                                    .child(item.label)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                            cx.stop_propagation();
                                            this.apply_menu_action(id, action);
                                            cx.notify();
                                        }),
                                    )
                            })
                            .collect()
                    };
                    div()
                        .absolute()
                        .top(px(PANE_HEADER_HEIGHT + 2.0))
                        .right(px(6.0))
                        .w(px(176.0))
                        .py(px(4.0))
                        .bg(rgb(BAR_COLOR))
                        .border_1()
                        .border_color(rgb(BORDER_COLOR))
                        .rounded(px(4.0))
                        .flex()
                        .flex_col()
                        .children(rows)
                });

                let focus_handle = focus.clone();
                pane_box(place.rect, is_focused)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            focus_handle.focus(window, cx);
                            this.on_pane_press(id, event);
                            cx.notify();
                        }),
                    )
                    .on_scroll(cx.listener(move |this, event: &ScrollEvent, _window, cx| {
                        this.on_pane_scroll(id, event, cx);
                    }))
                    .child(header)
                    .child(
                        div()
                            .flex_1()
                            .p(px(PANE_PADDING))
                            .overflow_hidden()
                            .child(crate::grid_canvas(rows_data, self.cell_width)),
                    )
                    .children(menu_overlay)
            })
            .collect();

        let divider_elements: Vec<Div> = dividers
            .iter()
            .enumerate()
            .map(|(index, place)| {
                let element = absolute_box(place.rect).bg(rgb(DIVIDER_COLOR));
                if place.locked {
                    return element.cursor_default();
                }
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

        let (tabs, active_tab, status) = self.handle.read(|m| {
            let tabs: Vec<(TabId, String)> = m
                .visible_tabs()
                .iter()
                .map(|t| (t.id, t.title.clone()))
                .collect();
            (tabs, m.active_tab, m.status.clone())
        });

        let tab_buttons: Vec<Div> = tabs
            .into_iter()
            .map(|(id, title)| {
                let active = active_tab == Some(id);
                let focus_select = self.focus.clone();
                let focus_close = self.focus.clone();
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
                    .child(if let Some(rename) = self.renaming_tab.as_ref().filter(|r| r.tab == id) {
                        div()
                            .min_w(px(48.0))
                            .px(px(4.0))
                            .py(px(1.0))
                            .rounded(px(3.0))
                            .bg(rgb(SIDEBAR_COLOR))
                            .border_1()
                            .border_color(rgb(FOCUS_COLOR))
                            .text_color(rgb(TEXT_PRIMARY))
                            .flex()
                            .flex_row()
                            .items_center()
                            .child(rename.text.clone())
                            .child(div().w(px(1.0)).h(px(13.0)).bg(rgb(FOCUS_COLOR)))
                    } else {
                        div().child(title.clone())
                    })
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
                                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                    cx.stop_propagation();
                                    this.renaming_tab = None;
                                    focus_close.focus(window, cx);
                                    this.handle.close_tab(id);
                                    cx.notify();
                                }),
                            ),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            focus_select.focus(window, cx);
                            if event.click_count >= 2 {
                                this.renaming_tab = Some(TabRenameState {
                                    tab: id,
                                    text: title.clone(),
                                });
                            } else if this.renaming_tab.as_ref().is_some_and(|r| r.tab != id) {
                                this.renaming_tab = None;
                            }
                            this.handle.select_tab(id);
                            cx.notify();
                        }),
                    )
            })
            .collect();

        let focus_new_tab = self.focus.clone();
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
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                            this.renaming_tab = None;
                            focus_new_tab.focus(window, cx);
                            this.handle.new_tab();
                            cx.notify();
                        }),
                    ),
            );

        let empty_message = if status != Status::Connected {
            None
        } else if active_tab.is_none() {
            Some("This project has no open tabs. Click + claude, + agy, + opencode, or + shell below.")
        } else if pane_elements.is_empty() {
            Some("Empty tab. Click + claude, + agy, + opencode, or + shell below.")
        } else {
            None
        };
        let empty_state = empty_message.map(|message| {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(13.0))
                .text_color(rgb(TEXT_COLOR))
                .child(message)
        });

        let bounds_cell = self.pane_area_bounds.clone();
        let entity = cx.weak_entity();
        let pane_area = div()
            .flex_1()
            .relative()
            .overflow_hidden()
            .on_prepaint(move |bounds, _, cx| {
                let prev = bounds_cell.get();
                let changed = (f32::from(prev.size.width) - f32::from(bounds.size.width)).abs()
                    > 0.5
                    || (f32::from(prev.size.height) - f32::from(bounds.size.height)).abs() > 0.5
                    || (f32::from(prev.origin.x) - f32::from(bounds.origin.x)).abs() > 0.5
                    || (f32::from(prev.origin.y) - f32::from(bounds.origin.y)).abs() > 0.5;
                if changed {
                    bounds_cell.set(bounds);
                    _ = entity.update(cx, |_, cx| cx.notify());
                }
            })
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
            .children(empty_state)
            .children(pane_elements)
            .children(divider_elements);

        let (can_launch, active_project, worktrees, selected_wt) = self.handle.read(|m| {
            let proj = m.active_project();
            let wts = proj
                .and_then(|id| m.worktrees.get(&id).cloned())
                .unwrap_or_default();
            let sel = proj.and_then(|id| m.launch_worktree.get(&id).cloned());
            (active_tab.is_some() || !m.projects.is_empty(), proj, wts, sel)
        });
        let footer = self.footer_launchers(
            can_launch,
            active_project,
            &worktrees,
            selected_wt.as_deref(),
            cx,
        );
        let worktree_overlay = self.worktree_menu_overlay(
            active_project,
            &worktrees,
            selected_wt.as_deref(),
            cx,
        );

        div()
            .id("trm-centre")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(palette_background())
            .child(tab_bar)
            .child(pane_area)
            .child(footer)
            .children(worktree_overlay)
    }
}

fn palette_background() -> gpui_kit::Rgba {
    let c = palette::BACKGROUND;
    rgb(((u32::from(c.r)) << 16) | ((u32::from(c.g)) << 8) | u32::from(c.b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pane_menu_items_lists_neighbours_and_edge_moves() {
        let placed = vec![
            PanePlace {
                id: SessionId(1),
                rect: Rect::new(0.0, 0.0, 100.0, 100.0),
            },
            PanePlace {
                id: SessionId(2),
                rect: Rect::new(100.0, 0.0, 100.0, 100.0),
            },
        ];
        let items = pane_menu_items(SessionId(1), &placed);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].action, PaneMenuAction::Swap(SessionId(2)));
        assert_eq!(
            items[1].action,
            PaneMenuAction::MoveToEdge(MoveEdge::Bottom)
        );
        assert_eq!(items[2].action, PaneMenuAction::MoveToEdge(MoveEdge::Right));

        let single = vec![PanePlace {
            id: SessionId(1),
            rect: Rect::new(0.0, 0.0, 100.0, 100.0),
        }];
        assert!(pane_menu_items(SessionId(1), &single).is_empty());
    }
}
