//! Centre panel of the workbench: hosts the terminal tab bar, split panes,
//! pane headers with swap/move menu, dividers, and footer launchers.

use std::{cell::Cell, collections::HashMap, rc::Rc};

use alacritty_terminal::selection::SelectionType;
use gpui_kit::{
    App, AppContext as _, Bounds, ClickEvent, ClipboardItem, Context, Div, Entity, EventEmitter,
    FocusHandle, Focusable, IntoElement, KeyDownEvent, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, Render, ScrollDelta, ScrollEvent, Size,
    Subscription, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, ElementExt as _, Icon, Selectable as _, Sizable as _,
        button::{ButtonCustomVariant, ButtonVariants as _},
        dock::{BasePanel, Panel, PanelEvent},
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
        separator::Separator,
        tab::{Tab, TabBar},
    },
    div,
    prelude::{FluentBuilder as _, InteractiveElement as _, ParentElement as _, Styled as _},
    px, rgb,
};
use trm_proto::{
    Layout, MAX_TERMINAL_DIMENSION, MoveEdge, PaneGitInfo, ProjectId, SessionId, SplitAxis, TabId,
    WorktreeInfo,
};

use super::{
    catalogue::CENTRE_PANEL_NAME,
    controls::{icon_button, keep_control_keys, notice, text_button},
    git_strip::render_git_strip,
    layout_math::centre_pane_area,
    worktree_form,
};
use crate::{
    Drag, FONT_FAMILY, LINE_HEIGHT, MIN_COLS, MIN_ROWS, PANE_BORDER, PANE_HEADER_HEIGHT,
    PANE_PADDING, TAB_BAR_HEIGHT, absolute_box,
    client::{Handle, MouseModifiers, MouseStep, Status},
    geometry::{
        self, Direction, DividerPlace, GridSpot, PanePlace, PinMetrics, Rect, grid_spot,
        neighbor, ratio_for, with_ratio,
    },
    palette, pane_box,
    theme::{BRANCH_FG, WORKTREE_BG, WORKTREE_BORDER, WORKTREE_FG, WORKTREE_HOVER},
};

/// Height of the controls in the header of a pane, which is lower than a panel's rows.
const HEADER_CONTROL_HEIGHT: f32 = 18.0;
const TAB_MAX_WIDTH: f32 = 240.0;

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

/// The tab whose title is being edited.
struct TabRename {
    tab: TabId,
    title: Entity<InputState>,
    _title_events: Subscription,
}

fn mouse_modifiers(modifiers: Modifiers) -> MouseModifiers {
    MouseModifiers {
        shift: modifiers.shift,
        alt: modifiers.alt,
        control: modifiers.control,
    }
}

/// A left-button drag that started inside a pane.
#[derive(Clone, Copy)]
enum PaneDrag {
    /// Selects text in our own copy of the screen.
    Select(SessionId),
    /// Belongs to the program in the pane, which tracks the mouse. `at` is the last place told.
    Report { pane: SessionId, at: GridSpot },
}

pub struct CentrePanel {
    handle: Handle,
    focus: FocusHandle,
    cell_width: Pixels,
    drag: Option<Drag>,
    pane_drag: Option<PaneDrag>,
    renaming_tab: Option<TabRename>,
    placed_panes: Vec<PanePlace>,
    placed_dividers: Vec<DividerPlace>,
    pane_area_bounds: Rc<Cell<Bounds<Pixels>>>,
    scroll_remainder: HashMap<SessionId, f32>,
}

impl CentrePanel {
    pub fn set_handle(&mut self, handle: Handle) {
        self.handle = handle;
        self.drag = None;
        self.pane_drag = None;
        self.renaming_tab = None;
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
            pane_drag: None,
            renaming_tab: None,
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

    /// Where the first character of `pane` starts in the window.
    #[cfg(test)]
    pub fn text_origin(&self, pane: SessionId) -> Option<Point<Pixels>> {
        let rect = self.placed_panes.iter().find(|p| p.id == pane)?.rect;
        let inset = px(PANE_BORDER + PANE_PADDING);
        let offset = Point::new(
            px(rect.x) + inset,
            px(rect.y + PANE_HEADER_HEIGHT) + inset,
        );
        Some(self.pane_area_bounds.get().origin + offset)
    }

    #[cfg(test)]
    pub fn cell_width(&self) -> Pixels {
        self.cell_width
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
    }

    /// Edits the title of a tab in place: Enter saves it, Escape or leaving the field does not.
    fn rename_tab(&mut self, tab: TabId, title: &str, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(title.to_owned()));
        let events = cx.subscribe_in(
            &input,
            window,
            |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    let title = input.read(cx).value().trim().to_owned();
                    if let Some(rename) = this.renaming_tab.take()
                        && !title.is_empty()
                    {
                        this.handle.rename_tab(rename.tab, title);
                    }
                    this.focus.focus(window, cx);
                    cx.notify();
                }
                InputEvent::Blur => {
                    this.renaming_tab = None;
                    cx.notify();
                }
                InputEvent::Change | InputEvent::Focus => {}
            },
        );
        input.update(cx, |input, cx| input.focus(window, cx));
        self.renaming_tab = Some(TabRename {
            tab,
            title: input,
            _title_events: events,
        });
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.renaming_tab.is_some() && event.keystroke.key == "escape" {
            self.renaming_tab = None;
            self.focus.focus(window, cx);
            cx.notify();
            cx.stop_propagation();
            return;
        }
        keep_control_keys(&self.focus, window, cx);
    }

    /// Whether a window position is on the header of `pane`, above its text.
    fn on_header(&self, pane: SessionId, position: Point<Pixels>) -> bool {
        let top = f32::from(position.y - self.pane_area_bounds.get().origin.y);
        self.placed_panes
            .iter()
            .any(|p| p.id == pane && top < p.rect.y + PANE_BORDER + PANE_HEADER_HEIGHT)
    }

    /// A click starts a selection: by character, by word (double) or by line (triple). A program
    /// that tracks the mouse gets the click instead, because only it can keep a selection while
    /// it scrolls its own text. Shift selects here anyway, as in other terminals.
    fn on_pane_press(&mut self, pane: SessionId, event: &MouseDownEvent) {
        self.handle.focus(pane);
        if let Some(spot) = self.spot(pane, event.position) {
            if self.handle.tracks_mouse(pane) && !event.modifiers.shift {
                if !self.on_header(pane, event.position) {
                    self.handle.clear_selection(pane);
                    let modifiers = mouse_modifiers(event.modifiers);
                    self.handle
                        .report_mouse(pane, MouseStep::Press, spot, modifiers);
                    self.pane_drag = Some(PaneDrag::Report { pane, at: spot });
                }
                return;
            }
            let kind = match event.click_count {
                0 | 1 => SelectionType::Simple,
                2 => SelectionType::Semantic,
                _ => SelectionType::Lines,
            };
            self.handle.start_selection(pane, kind, spot);
            self.pane_drag = Some(PaneDrag::Select(pane));
        }
    }

    pub fn on_select_drag(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(drag) = self.pane_drag else { return };
        if event.pressed_button != Some(MouseButton::Left) {
            return self.end_selection(cx);
        }
        match drag {
            PaneDrag::Select(pane) => {
                if let Some(spot) = self.spot(pane, event.position) {
                    self.handle.extend_selection(pane, spot);
                }
            }
            PaneDrag::Report { pane, at } => {
                if let Some(spot) = self.spot(pane, event.position)
                    && (spot.col, spot.row) != (at.col, at.row)
                {
                    let modifiers = mouse_modifiers(event.modifiers);
                    self.handle
                        .report_mouse(pane, MouseStep::Drag, spot, modifiers);
                    self.pane_drag = Some(PaneDrag::Report { pane, at: spot });
                }
            }
        }
    }

    pub fn end_selection(&mut self, cx: &mut Context<Self>) {
        match self.pane_drag.take() {
            Some(PaneDrag::Select(pane)) => {
                if let Some(text) = self.handle.finish_selection(pane) {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            Some(PaneDrag::Report { pane, at }) => {
                self.handle
                    .report_mouse(pane, MouseStep::Release, at, MouseModifiers::default());
            }
            None => {}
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
        let modifiers = mouse_modifiers(event.modifiers);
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

    /// The buttons that open a pane, and the worktree it opens in.
    fn render_footer(&self, has_tab: bool, cx: &mut Context<Self>) -> Div {
        let (can_launch, project, worktrees, selected) = self.handle.read(|m| {
            let project = m.active_project();
            let worktrees = project
                .and_then(|id| m.worktrees.get(&id).cloned())
                .unwrap_or_default();
            let selected = project.and_then(|id| m.launch_worktree.get(&id).cloned());
            let can_launch = has_tab || !m.projects.is_empty();
            (can_launch, project, worktrees, selected)
        });
        let launcher = |name: &'static str, command: Option<Vec<String>>| {
            text_button(name, name)
                .icon(Icon::new(IconName::Plus))
                .disabled(!can_launch)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.focus.focus(window, cx);
                    this.handle.launch_bottom(command.clone());
                    cx.notify();
                }))
        };
        let launchers = [
            launcher("claude", Some(vec!["claude".to_owned()])),
            launcher(
                "agy",
                Some(vec![
                    "agy".to_owned(),
                    "--mode".to_owned(),
                    "auto".to_owned(),
                ]),
            ),
            launcher("opencode", Some(vec!["opencode".to_owned()])),
            launcher("shell", None),
        ];
        let picker = project
            .filter(|_| !worktrees.is_empty())
            .map(|project| self.render_worktree_picker(project, worktrees, selected, cx));
        let theme = cx.theme();
        div()
            .flex_none()
            .h(px(32.0))
            .px(px(12.0))
            .bg(theme.background)
            .border_t_1()
            .border_color(theme.border)
            .flex()
            .items_center()
            .gap(px(8.0))
            .children(picker)
            .children(launchers)
    }

    /// Chooses the git worktree in which the next pane opens.
    fn render_worktree_picker(
        &self,
        project: ProjectId,
        worktrees: Vec<WorktreeInfo>,
        selected: Option<String>,
        cx: &mut Context<Self>,
    ) -> Div {
        let current = selected
            .and_then(|path| worktrees.iter().find(|wt| wt.path == path))
            .or_else(|| worktrees.first());
        let label = current.map_or("principal", |wt| wt.name.as_str());
        let button = text_button("worktree-picker", format!("wt: {label}"))
            .dropdown_caret(true)
            .tooltip("Worktree of the next pane");
        let button = if current.is_some_and(|wt| !wt.is_main) {
            let tint = ButtonCustomVariant::new(cx)
                .foreground(rgb(WORKTREE_FG).into())
                .hover(rgb(WORKTREE_HOVER).into())
                .active(rgb(WORKTREE_BORDER).into());
            button
                .custom(tint)
                .bg(rgb(WORKTREE_BG))
                .border_1()
                .border_color(rgb(WORKTREE_BORDER))
        } else {
            button
        };
        let handle = self.handle.clone();
        let refreshed = self.handle.clone();
        div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(
                button
                    .dropdown_menu_with_anchor(gpui_kit::Anchor::BottomLeft, {
                        let centre = cx.entity();
                        move |menu, window, cx| {
                            // The daemon answers with the current list once the menu is open.
                            let mut shown = worktrees_of(&handle, project);
                            let handle = handle.clone();
                            let live = handle.clone();
                            cx.observe_in(&centre, window, move |menu, _, window, cx| {
                                let now = worktrees_of(&live, project);
                                if now != shown {
                                    shown = now;
                                    menu.rebuild(window, cx, |menu, _, _| {
                                        worktree_menu(menu, &live, project)
                                    });
                                }
                            })
                            .detach();
                            worktree_menu(menu, &handle, project)
                        }
                    })
                    .on_open_change(move |open, _, _| {
                        if *open {
                            refreshed.list_worktrees(project);
                        }
                    }),
            )
            .child(Separator::vertical().h(px(16.0)))
    }

    /// The name of the pane's branch, and what can be done with the pane.
    fn render_pane_header(&self, header: PaneHeader<'_>, cx: &mut Context<Self>) -> Div {
        let id = header.pane;
        let theme = cx.theme();
        let (bar, border) = if header.focused {
            (theme.muted, theme.border)
        } else {
            (theme.background, theme.border)
        };
        let scrolled = (header.scrolled > 0).then(|| {
            text_button(("pane-bottom", id.0), header.scrolled.to_string())
                .icon(Icon::new(IconName::ArrowDown))
                .h(px(HEADER_CONTROL_HEIGHT))
                .tooltip("Back to the latest output")
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.handle.scroll_to_bottom(id);
                    cx.notify();
                }))
        });
        let pin = header.pin.map(|pin| {
            let (label, tooltip) = match pin.pinned {
                Some(cells) => (format!("Pinned ({cells})"), "Let the pane change its size"),
                None => ("Pin".to_owned(), "Keep the size of the pane"),
            };
            let next = if pin.pinned.is_some() {
                None
            } else {
                Some(pin.size)
            };
            text_button(("pane-pin", id.0), label)
                .ghost()
                .selected(pin.pinned.is_some())
                .h(px(HEADER_CONTROL_HEIGHT))
                .tooltip(tooltip)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.handle.set_pane_pinned(id, next);
                    cx.notify();
                }))
        });
        let centre = cx.weak_entity();
        let items = header.menu;
        let menu = icon_button(("pane-menu", id.0), IconName::Ellipsis, "Pane actions")
            .h(px(HEADER_CONTROL_HEIGHT))
            .dropdown_menu_with_anchor(gpui_kit::Anchor::TopRight, move |menu, _, _| {
                if items.is_empty() {
                    return menu.item(PopupMenuItem::new("No split neighbours").disabled(true));
                }
                items.iter().fold(menu, |menu, item| {
                    let (centre, action) = (centre.clone(), item.action);
                    menu.item(PopupMenuItem::new(item.label).on_click(move |_, _, cx| {
                        _ = centre.update(cx, |centre, cx| {
                            centre.apply_menu_action(id, action);
                            cx.notify();
                        });
                    }))
                })
            });
        div()
            .flex_none()
            .h(px(PANE_HEADER_HEIGHT))
            .px(px(8.0))
            .bg(bar)
            .border_b_1()
            .border_color(border)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .children(header.git.map(render_git_strip)),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    // A press here is not one on the pane, which starts a selection.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .children(scrolled)
                    .children(pin)
                    .child(menu),
            )
    }

    fn render_tab(&self, id: TabId, title: String, cx: &mut Context<Self>) -> Tab {
        let close = icon_button(("tab-close", id.0), IconName::Close, "Close tab")
            .size(px(20.0))
            .mr(px(4.0))
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.focus.focus(window, cx);
                this.handle.close_tab(id);
                cx.notify();
            }));
        let tab = Tab::new().h_full().aria_label(title.clone()).suffix(close);
        if let Some(rename) = self.renaming_tab.as_ref().filter(|r| r.tab == id) {
            return tab.child(
                div()
                    .w(px(140.0))
                    .child(Input::new(&rename.title).xsmall().aria_label("Tab title")),
            );
        }
        tab.label(title.clone()).on_click(cx.listener(
            move |this, event: &ClickEvent, window, cx| {
                this.handle.select_tab(id);
                if event.click_count() >= 2 {
                    this.rename_tab(id, &title, window, cx);
                } else {
                    this.focus.focus(window, cx);
                }
                cx.notify();
            },
        ))
    }

    fn render_tab_bar(
        &self,
        tabs: Vec<(TabId, String)>,
        active: Option<TabId>,
        cx: &mut Context<Self>,
    ) -> Div {
        let selected = tabs.iter().position(|(id, _)| active == Some(*id));
        let tabs: Vec<Tab> = tabs
            .into_iter()
            .map(|(id, title)| self.render_tab(id, title, cx))
            .collect();
        div()
            .flex_none()
            .h(px(TAB_BAR_HEIGHT))
            .flex()
            .items_center()
            .bg(cx.theme().tab_bar)
            .child(
                TabBar::new("terminal-tabs")
                    .flex_initial()
                    .min_w(px(0.0))
                    .h_full()
                    .max_width(px(TAB_MAX_WIDTH))
                    .when_some(selected, |bar, index| bar.selected_index(index))
                    .children(tabs),
            )
            .child(
                icon_button("tab-new", IconName::Plus, "New tab")
                    .mx(px(4.0))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.focus.focus(window, cx);
                        this.handle.new_tab();
                        cx.notify();
                    })),
            )
    }
}

/// What the header of a pane shows.
struct PaneHeader<'a> {
    pane: SessionId,
    focused: bool,
    git: Option<&'a PaneGitInfo>,
    /// Lines the pane is scrolled up from its latest output.
    scrolled: usize,
    /// `None` if the pane's size depends on nothing that could be pinned.
    pin: Option<PinState>,
    menu: Vec<PaneMenuItem>,
}

struct PinState {
    pinned: Option<u16>,
    /// The size to pin, in cells along the axis of the split.
    size: u16,
}

fn worktrees_of(handle: &Handle, project: ProjectId) -> Vec<WorktreeInfo> {
    handle.read(|m| m.worktrees.get(&project).cloned().unwrap_or_default())
}

fn worktree_menu(menu: PopupMenu, handle: &Handle, project: ProjectId) -> PopupMenu {
    let selected = handle.read(|m| m.launch_worktree.get(&project).cloned());
    let items = worktrees_of(handle, project).into_iter().map(|wt| {
        let is_selected = match &selected {
            Some(path) => *path == wt.path,
            None => wt.is_main,
        };
        let path = (!wt.is_main).then(|| wt.path.clone());
        let handle = handle.clone();
        PopupMenuItem::element(move |_, cx| worktree_label(&wt, cx))
            .checked(is_selected)
            .on_click(move |_, _, _| handle.set_launch_worktree(project, path.clone()))
    });
    let created = handle.clone();
    let menu = menu.label("Open the next pane in");
    items.fold(menu, PopupMenu::item).separator().item(
        PopupMenuItem::new("New worktree…")
            .icon(Icon::new(IconName::Plus))
            .on_click(move |_, window, cx| {
                worktree_form::open(created.clone(), project, window, cx);
            }),
    )
}

/// A worktree and the branch checked out in it.
fn worktree_label(worktree: &WorktreeInfo, cx: &App) -> Div {
    let theme = cx.theme();
    let name = if worktree.is_main {
        theme.foreground
    } else {
        rgb(WORKTREE_FG).into()
    };
    let branch = if matches!(worktree.branch.as_deref(), Some("main" | "master")) {
        theme.muted_foreground
    } else {
        rgb(BRANCH_FG).into()
    };
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.0))
        .font_family(FONT_FAMILY)
        .text_xs()
        .child(div().text_color(name).child(worktree.name.clone()))
        .child(
            div().text_color(branch).child(
                worktree
                    .branch
                    .as_deref()
                    .unwrap_or("(detached)")
                    .to_owned(),
            ),
        )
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
                let (rows_data, scrolled) = self.handle.read(|m| {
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

                let pinned = pinned_map.get(&id).copied();
                let parent_axis = layout
                    .as_ref()
                    .and_then(|l| l.parent_slot(id))
                    .map(|(axis, _)| axis);
                let can_pin = pinned.is_none()
                    && parent_axis.is_some()
                    && layout
                        .as_ref()
                        .is_some_and(|l| !sibling_is_pinned(l, id, &pinned_map));
                let (fit_cols, fit_rows) = self.fit(place.rect);
                let pin = (pinned.is_some() || can_pin).then_some(PinState {
                    pinned,
                    size: match parent_axis {
                        Some(SplitAxis::Vertical) => fit_rows,
                        _ => fit_cols,
                    },
                });
                let header = self.render_pane_header(
                    PaneHeader {
                        pane: id,
                        focused: is_focused,
                        git: pane_git_map.get(&id),
                        scrolled,
                        pin,
                        menu: pane_menu_items_with_pins(id, &panes, &pinned_map),
                    },
                    cx,
                );

                let focus_handle = focus.clone();
                pane_box(place.rect, is_focused)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            focus_handle.focus(window, cx);
                            this.on_pane_press(id, event);
                            if window.is_window_active() {
                                this.handle.acknowledge_agent(id);
                            }
                            cx.notify();
                        }),
                    )
                    .on_scroll(cx.listener(move |this, event: &ScrollEvent, window, cx| {
                        if window.is_window_active() {
                            this.handle.acknowledge_agent(id);
                        }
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
            })
            .collect();

        let divider_color = cx.theme().accent;
        let divider_elements: Vec<Div> = dividers
            .iter()
            .enumerate()
            .map(|(index, place)| {
                let element = absolute_box(place.rect).bg(divider_color);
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

        let tab_bar = self.render_tab_bar(tabs, active_tab, cx);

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
                .child(notice(message, cx).text_sm())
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

        let footer = self.render_footer(active_tab.is_some(), cx);

        div()
            .id("trm-centre")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(palette_background())
            .child(tab_bar)
            .child(pane_area)
            .child(footer)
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
