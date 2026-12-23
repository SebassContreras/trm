//! Dockable Files panel for the workbench.

use gpui_kit::{
    AnyElement, App, Context, Div, EventEmitter, FocusHandle, Focusable, IntoElement, Render,
    SharedString, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        dock::{BasePanel, Panel, PanelEvent},
        scroll::ScrollableElement as _,
    },
    div,
    prelude::{
        FluentBuilder as _, InteractiveElement as _, ParentElement as _,
        StatefulInteractiveElement as _, Styled as _,
    },
    px, relative,
};
use trm_proto::{FsKind, ProjectId};

use super::{
    catalogue::FILES_PANEL_NAME,
    controls::{disclosure_icon, icon_button, notice, panel_root, row_button, viewer_header},
    tool_panel::ToolPanel,
};
use crate::{
    FONT_FAMILY,
    client::Handle,
    files::{self, Preview, Row, human_size, preview_lines},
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

impl FilesPanel {
    fn render_row(&self, project: ProjectId, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let is_dir = row.kind == FsKind::Dir;
        let icon = match (row.kind, row.expanded) {
            (FsKind::Dir, true) => IconName::FolderOpen,
            (FsKind::Dir, false) => IconName::Folder,
            (FsKind::Symlink, _) => IconName::FileSymlink,
            _ => IconName::File,
        };
        let theme = cx.theme();
        let indent = px(14.0 * row.depth as f32);
        if row.truncated {
            return notice(row.name.clone(), cx)
                .py(px(4.0))
                .pl(px(26.0) + indent)
                .into_any_element();
        }
        let content = div()
            .w_full()
            .min_w(px(0.0))
            .pl(indent)
            .flex()
            .items_center()
            .gap(px(6.0))
            .text_color(theme.muted_foreground)
            .child(
                div()
                    .flex_none()
                    .w(px(12.0))
                    .when(is_dir, |this| this.child(disclosure_icon(row.expanded))),
            )
            .child(Icon::new(icon).xsmall())
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_color(theme.foreground)
                    .child(row.name.clone()),
            )
            .when(!is_dir, |this| {
                this.child(div().flex_none().child(human_size(row.size)))
            });
        let path = row.path.clone();
        row_button(SharedString::from(format!("file-{path}")))
            .when(is_dir, |this| this.aria_expanded(row.expanded))
            .accessibility_label(row.name.clone())
            .tooltip(path.clone())
            .child(content)
            .on_click(cx.listener(move |this, _, _, cx| {
                if is_dir {
                    this.handle.fs_toggle(project, path.clone());
                } else {
                    this.handle.fs_preview(project, path.clone());
                }
                cx.notify();
            }))
            .into_any_element()
    }

    fn render_preview(&self, preview: &Preview, cx: &mut Context<Self>) -> Div {
        let size = human_size(preview.size);
        let cut = if preview.truncated {
            " · first part only"
        } else {
            ""
        };
        let lines: Vec<Div> = if preview.binary {
            vec![div().child(format!("binary file, {size}"))]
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
        let close = icon_button("files-close-preview", IconName::Close, "Close preview").on_click(
            cx.listener(|this, _, _, cx| {
                this.handle.fs_close_preview();
                cx.notify();
            }),
        );
        div()
            .flex_none()
            .h(px(280.0))
            .max_h(relative(0.6))
            .flex()
            .flex_col()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(viewer_header(
                format!("{} · {size}{cut}", preview.path),
                close,
                cx,
            ))
            .child(
                div()
                    .id("files-preview")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_scroll()
                    .px(px(12.0))
                    .py(px(8.0))
                    .font_family(FONT_FAMILY)
                    .text_size(px(11.0))
                    .children(lines),
            )
    }
}

impl Render for FilesPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let panel = panel_root("files-panel", &self.focus, cx);
        let Some(project) = self.handle.read(|m| m.active_tab_info().map(|t| t.project)) else {
            return panel.child(notice("Open a project to see its files.", cx));
        };
        // Asks the daemon once per project; later calls do nothing.
        self.handle.fs_open(project);

        let (rows, preview) = self.handle.read(|m| {
            (
                files::rows(project, &m.fs_listings, &m.fs_expanded),
                m.fs_preview.clone().filter(|p| p.project == project),
            )
        });
        let rows: Vec<AnyElement> = rows
            .iter()
            .map(|row| self.render_row(project, row, cx))
            .collect();
        panel
            .child(
                div().flex_1().min_h(px(0.0)).child(
                    div()
                        .size_full()
                        .p(px(4.0))
                        .flex()
                        .flex_col()
                        .children(rows)
                        .overflow_y_scrollbar(),
                ),
            )
            .children(preview.map(|preview| self.render_preview(&preview, cx)))
    }
}
