//! Centre panel of the workbench: hosts the terminal tab bar, split panes,
//! dividers, and footer launchers while keeping daemon-owned ratio layout.

use std::{cell::Cell, rc::Rc};

use alacritty_terminal::selection::SelectionType;
use gpui_kit::{
    App, Bounds, ClipboardItem, Context, Div, EventEmitter, FocusHandle, Focusable, IntoElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Render, Size,
    Window,
    component::{
        ElementExt as _,
        dock::{BasePanel, Panel, PanelEvent},
    },
    div,
    prelude::{InteractiveElement as _, ParentElement as _, Styled as _},
    px, rgb,
};
use trm_proto::{MAX_TERMINAL_DIMENSION, SessionId, SplitAxis, TabId};

use super::{catalogue::CENTRE_PANEL_NAME, layout_math::centre_pane_area};
use crate::{
    AgentState, BAR_COLOR, BORDER_COLOR, DIVIDER_COLOR, Drag, LINE_HEIGHT, MIN_COLS, MIN_ROWS,
    PANE_BORDER, PANE_PADDING, SIDEBAR_COLOR, TAB_ACTIVE_COLOR, TAB_BAR_HEIGHT, TEXT_COLOR,
    TEXT_PRIMARY, absolute_box,
    client::{Handle, Status},
    geometry::{self, DividerPlace, GridSpot, PanePlace, Rect, grid_spot, ratio_for, with_ratio},
    grid_lines, palette, pane_box, status_dot,
};

pub struct CentrePanel {
    handle: Handle,
    focus: FocusHandle,
    cell_width: Pixels,
    drag: Option<Drag>,
    selecting: Option<SessionId>,
    placed_panes: Vec<PanePlace>,
    placed_dividers: Vec<DividerPlace>,
    pane_area_bounds: Rc<Cell<Bounds<Pixels>>>,
}

impl CentrePanel {
    pub fn new(handle: Handle, cell_width: Pixels, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        Self {
            handle,
            focus,
            cell_width,
            drag: None,
            selecting: None,
            placed_panes: Vec::new(),
            placed_dividers: Vec::new(),
            pane_area_bounds: Rc::new(Cell::new(Bounds::new(
                Point::default(),
                Size::new(px(900.0), px(600.0)),
            ))),
        }
    }

    pub fn placed_panes(&self) -> &[PanePlace] {
        &self.placed_panes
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
            f32::from(position.y - origin.y) - rect.y - inset,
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

        let layout = self.handle.read(|m| m.active_layout().cloned());
        let (panes, dividers) = layout
            .as_ref()
            .map(|layout| geometry::place(layout, area))
            .unwrap_or_default();
        self.placed_panes = panes.clone();
        self.placed_dividers = dividers.clone();

        for place in &panes {
            let (cols, rows) = self.fit(place.rect);
            self.handle.resize(place.id, cols, rows);
        }

        let focused = self.handle.read(|m| m.focused);
        let focus = self.focus.clone();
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

        let (tabs, active_tab, status) = self.handle.read(|m| {
            let tabs: Vec<(TabId, String, Option<AgentState>)> = m
                .visible_tabs()
                .iter()
                .map(|t| (t.id, t.title.clone(), m.tab_agent(t.id)))
                .collect();
            (tabs, m.active_tab, m.status.clone())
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
            .children(no_tabs)
            .children(pane_elements)
            .children(divider_elements);

        let footer = self.footer_launchers(active_tab, cx);

        div()
            .id("trm-centre")
            .track_focus(&self.focus)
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
