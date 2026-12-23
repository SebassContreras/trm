//! Dockable Source Control (Git) panel for the workbench.

use gpui_kit::{
    App, Context, Div, EventEmitter, FocusHandle, Focusable, IntoElement, MouseButton,
    MouseDownEvent, Render, Window,
    component::{
        Sizable as _,
        button::{Button, ButtonVariants as _},
        dock::{BasePanel, Panel, PanelEvent},
    },
    div,
    prelude::{
        InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _, Styled as _,
    },
    px, rgb,
};

use super::{
    catalogue::GIT_PANEL_NAME, git_strip::render_git_strip, small_button, tool_panel::ToolPanel,
};
use crate::{
    BAR_COLOR, BORDER_COLOR, FOCUS_COLOR, FONT_FAMILY, SIDEBAR_COLOR, TAB_ACTIVE_COLOR,
    TEXT_COLOR, TEXT_MUTED,
    changes::{self, GitView, LineKind},
    client::Handle,
};

pub struct GitPanel {
    handle: Handle,
    focus: FocusHandle,
}

impl GitPanel {
    pub fn new(handle: Handle, cx: &mut Context<Self>) -> Self {
        Self {
            handle,
            focus: cx.focus_handle(),
        }
    }
}

impl ToolPanel for GitPanel {
    fn set_handle(&mut self, handle: Handle) {
        self.handle = handle;
    }
}

impl BasePanel for GitPanel {
    fn panel_name(&self) -> &'static str {
        GIT_PANEL_NAME
    }

    fn closable(&self, _: &App) -> bool {
        true
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for GitPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Source Control"
    }

    fn toolbar_buttons(
        &mut self,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Vec<Button>> {
        let (target, fetching) = self
            .handle
            .read(|m| (m.active_project().map(|p| (p, m.focused)), m.git_fetching));
        let (project, session) = target?;
        let handle = self.handle.clone();
        let label = if fetching { "Fetching…" } else { "↻ Fetch" };
        let fetch_btn = Button::new("git-fetch")
            .label(label)
            .xsmall()
            .ghost()
            .tooltip("Run git fetch --prune to refresh ahead/behind counts")
            .on_click(move |_, _, _| {
                handle.git_fetch(project, session);
            });
        Some(vec![fetch_btn])
    }
}

impl EventEmitter<PanelEvent> for GitPanel {}

impl Focusable for GitPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for GitPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let message = |text: String| {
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
        let Some((project, focused)) = self
            .handle
            .read(|m| m.active_project().map(|p| (p, m.focused)))
        else {
            return message("Open a project to see its changes.".to_owned());
        };
        let (view, diff) = self.handle.read(|m| {
            let matched_git = m
                .git
                .clone()
                .filter(|(p, _, _)| *p == project)
                .map(|(_, s, view)| (s, view));
            (
                matched_git,
                m.git_diff.clone().filter(|d| d.project == project),
            )
        });
        let (view_session, branch, summary, change_list, truncated) = match view {
            None => return message("Reading git…".to_owned()),
            Some((_, GitView::NotARepository)) => {
                return message("This directory is not in a git repository.".to_owned());
            }
            Some((
                session,
                GitView::Repo {
                    branch,
                    summary,
                    changes,
                    truncated,
                },
            )) => (session, branch, summary, changes, truncated),
        };
        let active_session = view_session.or(focused);
        let sections = changes::sections(&change_list);

        let heading = |text: String| {
            div()
                .flex_none()
                .px(px(12.0))
                .pt(px(10.0))
                .pb(px(4.0))
                .text_size(px(11.0))
                .text_color(rgb(FOCUS_COLOR))
                .child(text)
        };
        let open = diff.as_ref().map(|d| (d.path.clone(), d.staged));
        let rows_of = |rows: &[changes::ChangeRow]| -> Vec<Div> {
            rows.iter()
                .map(|row| {
                    let (name, dir) = changes::split_path(&row.path);
                    let selected = open
                        .as_ref()
                        .is_some_and(|(path, staged)| *path == row.path && *staged == row.staged);
                    let path = row.path.clone();
                    let staged = row.staged;
                    div()
                        .flex_none()
                        .h(px(22.0))
                        .px(px(12.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .overflow_hidden()
                        .text_size(px(12.0))
                        .bg(rgb(if selected {
                            TAB_ACTIVE_COLOR
                        } else {
                            SIDEBAR_COLOR
                        }))
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                this.handle
                                    .git_diff(project, active_session, path.clone(), staged);
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .flex_none()
                                .w(px(10.0))
                                .text_color(rgb(changes::kind_color(row.kind)))
                                .child(changes::letter(row.kind)),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_color(rgb(0xe6e6e6))
                                .child(name.to_owned()),
                        )
                        .child(
                            div()
                                .overflow_hidden()
                                .text_size(px(11.0))
                                .text_color(rgb(0x666666))
                                .child(dir.to_owned()),
                        )
                })
                .collect()
        };

        let header_box = match &summary {
            Some(info) => div()
                .flex_none()
                .px(px(12.0))
                .py(px(8.0))
                .border_b_1()
                .border_color(rgb(BORDER_COLOR))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(render_git_strip(info))
                .child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .font_family(FONT_FAMILY)
                        .text_size(px(10.0))
                        .text_color(rgb(TEXT_MUTED))
                        .child(info.toplevel.clone()),
                ),
            None => {
                let title = match &branch {
                    Some(name) => format!("on {name}"),
                    None => "detached HEAD".to_owned(),
                };
                div()
                    .flex_none()
                    .px(px(12.0))
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(rgb(BORDER_COLOR))
                    .text_size(px(11.0))
                    .text_color(rgb(TEXT_COLOR))
                    .child(title)
            }
        };
        let mut list = div()
            .id("git-changes")
            .flex_1()
            .overflow_y_scroll()
            .child(header_box);
        if sections.staged.is_empty() && sections.unstaged.is_empty() {
            list = list.child(
                div()
                    .px(px(12.0))
                    .py(px(8.0))
                    .text_size(px(12.0))
                    .text_color(rgb(TEXT_COLOR))
                    .child("No changes."),
            );
        }
        if !sections.staged.is_empty() {
            list = list
                .child(heading(format!(
                    "STAGED CHANGES ({})",
                    sections.staged.len()
                )))
                .children(rows_of(&sections.staged));
        }
        if !sections.unstaged.is_empty() {
            list = list
                .child(heading(format!("CHANGES ({})", sections.unstaged.len())))
                .children(rows_of(&sections.unstaged));
        }
        if truncated {
            list = list.child(
                div()
                    .px(px(12.0))
                    .py(px(8.0))
                    .text_size(px(12.0))
                    .text_color(rgb(TEXT_COLOR))
                    .child("… more files not shown"),
            );
        }

        let mut panel = div()
            .track_focus(&self.focus)
            .size_full()
            .bg(rgb(SIDEBAR_COLOR))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(list);
        if let Some(diff) = diff {
            let body: Vec<Div> = changes::diff_lines(&diff.text, 3000, 200)
                .into_iter()
                .map(|(kind, line)| {
                    let (color, background) = match kind {
                        LineKind::Header => (0x888888, None),
                        LineKind::Hunk => (0x6aa3e8, None),
                        LineKind::Added => (0x9be0ae, Some(0x1f3a28)),
                        LineKind::Removed => (0xf0a090, Some(0x442522)),
                        LineKind::Context => (0xcccccc, None),
                    };
                    let line = div()
                        .flex_none()
                        .h(px(16.0))
                        .px(px(10.0))
                        .whitespace_nowrap()
                        .text_color(rgb(color))
                        .child(line);
                    match background {
                        Some(bg) => line.bg(rgb(bg)),
                        None => line,
                    }
                })
                .collect();
            let side = if diff.staged {
                "staged"
            } else {
                "working tree"
            };
            let note = if diff.truncated {
                format!("{} · {side} · cut", diff.path)
            } else {
                format!("{} · {side}", diff.path)
            };
            panel = panel.child(
                div()
                    .flex_none()
                    .h(px(380.0))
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
                            .child(div().overflow_hidden().whitespace_nowrap().child(note))
                            .child(small_button("close").on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                    this.handle.git_close_diff();
                                    cx.notify();
                                }),
                            )),
                    )
                    .child(if body.is_empty() {
                        div()
                            .id("git-diff-empty")
                            .px(px(10.0))
                            .py(px(6.0))
                            .text_size(px(11.0))
                            .text_color(rgb(TEXT_COLOR))
                            .child("No textual changes (binary or mode-only).")
                    } else {
                        div()
                            .id("git-diff")
                            .flex_1()
                            .overflow_scroll()
                            .py(px(4.0))
                            .font_family(FONT_FAMILY)
                            .text_size(px(11.0))
                            .children(body)
                    }),
            );
        }
        panel
    }
}
