//! Dockable Files panel for the workbench.

use gpui_kit::{
    App, Context, Div, EventEmitter, FocusHandle, Focusable, IntoElement, MouseButton,
    MouseDownEvent, Render, Window,
    component::dock::{BasePanel, Panel, PanelEvent},
    div,
    prelude::{
        InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _, Styled as _,
    },
    px, rgb,
};
use trm_proto::FsKind;

use super::{catalogue::FILES_PANEL_NAME, small_button, tool_panel::ToolPanel};
use crate::{
    BAR_COLOR, FONT_FAMILY, SIDEBAR_COLOR, TEXT_COLOR, TEXT_MUTED,
    client::Handle,
    files::{self, human_size, preview_lines},
};

pub struct FilesPanel {
    handle: Handle,
    focus: FocusHandle,
}

impl FilesPanel {
    pub fn new(handle: Handle, cx: &mut Context<Self>) -> Self {
        Self {
            handle,
            focus: cx.focus_handle(),
        }
    }
}

impl ToolPanel for FilesPanel {
    fn set_handle(&mut self, handle: Handle) {
        self.handle = handle;
    }
}

impl BasePanel for FilesPanel {
    fn panel_name(&self) -> &'static str {
        FILES_PANEL_NAME
    }

    fn closable(&self, _: &App) -> bool {
        true
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for FilesPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Files"
    }
}

impl EventEmitter<PanelEvent> for FilesPanel {}

impl Focusable for FilesPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for FilesPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let message = |text: &'static str| {
            div()
                .track_focus(&self.focus)
                .size_full()
                .bg(rgb(SIDEBAR_COLOR))
                .px(px(12.0))
                .py(px(8.0))
                .text_size(px(12.0))
                .text_color(rgb(TEXT_COLOR))
                .child(text)
        };
        let Some(project) = self.handle.read(|m| m.active_tab_info().map(|t| t.project)) else {
            return message("Open a project to see its files.");
        };
        // Asks the daemon once per project; later calls do nothing.
        self.handle.fs_open(project);

        let (rows, preview) = self.handle.read(|m| {
            (
                files::rows(project, &m.fs_listings, &m.fs_expanded),
                m.fs_preview.clone().filter(|p| p.project == project),
            )
        });

        let tree_rows: Vec<Div> = rows
            .into_iter()
            .map(|row| {
                let marker = match (row.kind, row.expanded) {
                    (FsKind::Dir, true) => "v",
                    (FsKind::Dir, false) => ">",
                    (FsKind::Symlink, _) => "~",
                    _ => " ",
                };
                let line = div()
                    .flex_none()
                    .h(px(22.0))
                    .pl(px(8.0 + 14.0 * row.depth as f32))
                    .pr(px(8.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .overflow_hidden()
                    .text_size(px(12.0))
                    .text_color(rgb(if row.kind == FsKind::Dir {
                        0xe6e6e6
                    } else {
                        TEXT_COLOR
                    }))
                    .child(div().flex_none().w(px(8.0)).child(marker))
                    .child(div().overflow_hidden().child(row.name.clone()));
                if row.truncated {
                    return line;
                }
                let path = row.path.clone();
                let is_dir = row.kind == FsKind::Dir;
                let line = if is_dir {
                    line
                } else {
                    line.child(
                        div()
                            .flex_none()
                            .text_color(rgb(TEXT_MUTED))
                            .child(human_size(row.size)),
                    )
                };
                line.cursor_pointer().on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                        if is_dir {
                            this.handle.fs_toggle(project, path.clone());
                        } else {
                            this.handle.fs_preview(project, path.clone());
                        }
                        cx.notify();
                    }),
                )
            })
            .collect();

        let mut panel = div()
            .track_focus(&self.focus)
            .size_full()
            .bg(rgb(SIDEBAR_COLOR))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                div()
                    .id("files-tree")
                    .flex_1()
                    .overflow_y_scroll()
                    .children(tree_rows),
            );
        if let Some(preview) = preview {
            let body: Vec<Div> = if preview.binary {
                vec![div().child(format!("binary file, {}", human_size(preview.size)))]
            } else {
                preview_lines(&preview.text, 400, 160)
                    .into_iter()
                    .map(|line| {
                        div()
                            .flex_none()
                            .h(px(16.0))
                            .whitespace_nowrap()
                            .child(line)
                    })
                    .collect()
            };
            let note = if preview.truncated {
                format!("{} · first part only", human_size(preview.size))
            } else {
                human_size(preview.size)
            };
            panel = panel.child(
                div()
                    .flex_none()
                    .h(px(280.0))
                    .flex()
                    .flex_col()
                    .border_t(px(1.0))
                    .border_color(rgb(BAR_COLOR))
                    .child(
                        div()
                            .flex_none()
                            .h(px(26.0))
                            .px(px(10.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .bg(rgb(BAR_COLOR))
                            .text_size(px(11.0))
                            .text_color(rgb(TEXT_COLOR))
                            .child(
                                div()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .child(format!("{} · {note}", preview.path)),
                            )
                            .child(small_button("close").on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                    this.handle.fs_close_preview();
                                    cx.notify();
                                }),
                            )),
                    )
                    .child(
                        div()
                            .id("files-preview")
                            .flex_1()
                            .overflow_scroll()
                            .px(px(10.0))
                            .py(px(6.0))
                            .font_family(FONT_FAMILY)
                            .text_size(px(11.0))
                            .text_color(rgb(0xcccccc))
                            .children(body),
                    ),
            );
        }
        panel
    }
}
