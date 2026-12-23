//! Dockable Source Control (Git) panel for the workbench.

use gpui_kit::{
    AnyElement, App, Context, Div, EventEmitter, FocusHandle, Focusable, IntoElement, Render,
    SharedString, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Selectable as _,
        button::{Button, ButtonVariants as _},
        dock::{BasePanel, Panel, PanelEvent},
        scroll::ScrollableElement as _,
    },
    div,
    prelude::{
        InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _, Styled as _,
    },
    px, relative, rgb,
};
use trm_proto::{ProjectId, SessionId};

use super::{
    catalogue::GIT_PANEL_NAME,
    controls::{
        icon_button, notice, panel_root, row_button, section_heading, text_button, viewer_header,
    },
    git_strip::render_git_strip_wrapped,
    tool_panel::ToolPanel,
};
use crate::{
    FONT_FAMILY,
    changes::{self, ChangeRow, DiffView, GitView, LineKind},
    client::Handle,
    theme,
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
        let fetch_btn = text_button("git-fetch", if fetching { "Fetching…" } else { "Fetch" })
            .icon(Icon::new(IconName::RefreshCw))
            .loading(fetching)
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

impl GitPanel {
    fn message(&self, text: &'static str, cx: &App) -> AnyElement {
        panel_root("git-panel", &self.focus, cx)
            .child(notice(text, cx))
            .into_any_element()
    }

    /// The files of one side, each of which opens its diff.
    fn render_changes(
        &self,
        rows: &[ChangeRow],
        project: ProjectId,
        session: Option<SessionId>,
        open: Option<&DiffView>,
        cx: &mut Context<Self>,
    ) -> Vec<Button> {
        rows.iter()
            .map(|row| {
                let (name, dir) = changes::split_path(&row.path);
                let selected = open.is_some_and(|d| d.path == row.path && d.staged == row.staged);
                let path = row.path.clone();
                let staged = row.staged;
                let side = if staged { "staged" } else { "changed" };
                let theme = cx.theme();
                row_button(SharedString::from(format!("git-{side}-{path}")))
                    .selected(selected)
                    .aria_selected(selected)
                    .accessibility_label(format!("{} {path}", changes::letter(row.kind)))
                    .tooltip(path.clone())
                    .child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_none()
                                    .w(px(10.0))
                                    .text_color(rgb(changes::kind_color(row.kind)))
                                    .child(changes::letter(row.kind)),
                            )
                            .child(
                                div()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_color(theme.foreground)
                                    .child(name.to_owned()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_color(theme.muted_foreground)
                                    .child(dir.to_owned()),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.handle.git_diff(project, session, path.clone(), staged);
                        cx.notify();
                    }))
            })
            .collect()
    }

    fn render_diff(&self, diff: &DiffView, cx: &mut Context<Self>) -> Div {
        let side = if diff.staged {
            "staged"
        } else {
            "working tree"
        };
        let cut = if diff.truncated { " · cut" } else { "" };
        let close = icon_button("git-close-diff", IconName::Close, "Close diff").on_click(
            cx.listener(|this, _, _, cx| {
                this.handle.git_close_diff();
                cx.notify();
            }),
        );
        let theme = cx.theme();
        let lines: Vec<Div> = changes::diff_lines(&diff.text, 3000, 200)
            .into_iter()
            .map(|(kind, line)| {
                let row = div()
                    .flex_none()
                    .h(px(16.0))
                    .px(px(12.0))
                    .whitespace_nowrap()
                    .child(line);
                match kind {
                    LineKind::Header => row.text_color(theme.muted_foreground),
                    LineKind::Hunk => row.text_color(rgb(theme::DIFF_HUNK)),
                    LineKind::Added => row
                        .text_color(rgb(theme::DIFF_ADDED_FG))
                        .bg(rgb(theme::DIFF_ADDED_BG)),
                    LineKind::Removed => row
                        .text_color(rgb(theme::DIFF_REMOVED_FG))
                        .bg(rgb(theme::DIFF_REMOVED_BG)),
                    LineKind::Context => row.text_color(theme.foreground),
                }
            })
            .collect();
        let body = if lines.is_empty() {
            notice("No textual changes (binary or mode-only).", cx).into_any_element()
        } else {
            div()
                .id("git-diff")
                .flex_1()
                .min_h(px(0.0))
                .overflow_scroll()
                .py(px(4.0))
                .font_family(FONT_FAMILY)
                .text_size(px(11.0))
                .children(lines)
                .into_any_element()
        };
        div()
            .flex_none()
            .h(px(380.0))
            .max_h(relative(0.6))
            .flex()
            .flex_col()
            .border_t_1()
            .border_color(theme.border)
            .child(viewer_header(
                format!("{} · {side}{cut}", diff.path),
                close,
                cx,
            ))
            .child(body)
    }
}

impl Render for GitPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some((project, focused)) = self
            .handle
            .read(|m| m.active_project().map(|p| (p, m.focused)))
        else {
            return self.message("Open a project to see its changes.", cx);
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
            None => return self.message("Reading git…", cx),
            Some((_, GitView::NotARepository)) => {
                return self.message("This directory is not in a git repository.", cx);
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
        let session = view_session.or(focused);
        let sections = changes::sections(&change_list);

        let header = div()
            .flex_none()
            .px(px(12.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(cx.theme().border)
            .flex()
            .flex_col()
            .gap(px(4.0))
            .text_xs()
            .text_color(cx.theme().muted_foreground);
        let header = match &summary {
            Some(info) => header.child(render_git_strip_wrapped(info)).child(
                div()
                    .truncate()
                    .font_family(FONT_FAMILY)
                    .child(info.toplevel.clone()),
            ),
            None => header.child(match &branch {
                Some(name) => format!("on {name}"),
                None => "detached HEAD".to_owned(),
            }),
        };

        let mut list = div().size_full().flex().flex_col().px(px(4.0)).pb(px(8.0));
        for (title, rows) in [
            ("Staged changes", &sections.staged),
            ("Changes", &sections.unstaged),
        ] {
            if !rows.is_empty() {
                list = list
                    .child(section_heading(format!("{title} ({})", rows.len()), cx).px(px(8.0)))
                    .children(self.render_changes(rows, project, session, diff.as_ref(), cx));
            }
        }
        if sections.staged.is_empty() && sections.unstaged.is_empty() {
            list = list.child(notice("No changes.", cx).px(px(8.0)));
        }
        if truncated {
            list = list.child(notice("… more files not shown", cx).px(px(8.0)));
        }

        panel_root("git-panel", &self.focus, cx)
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .child(list.overflow_y_scrollbar()),
            )
            .children(diff.map(|diff| self.render_diff(&diff, cx)))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use trm_proto::{
        ClientMessage, GitChange, GitChangeKind, ProjectInfo, ServerMessage, TabId, TabInfo,
    };

    use super::*;
    use crate::{
        client::TestDaemon,
        workbench::controls::test_support::{assert_fit, click, is_shown, open_narrow},
    };

    const PROJECT: ProjectId = ProjectId(7);

    #[gpui_kit::test]
    fn a_changed_file_opens_its_diff(cx: &mut TestAppContext) {
        let daemon = TestDaemon::new();
        let path = "crates/some-crate/src/a_file_with_a_very_long_name.rs";
        daemon.answer(ServerMessage::Projects {
            projects: vec![ProjectInfo {
                id: PROJECT,
                name: "app".to_owned(),
                root: "/app".to_owned(),
            }],
        });
        daemon.answer(ServerMessage::Tabs {
            tabs: vec![TabInfo {
                id: TabId(1),
                project: PROJECT,
                title: "main".to_owned(),
                layout: None,
            }],
        });
        daemon.handle().select_project(PROJECT);
        daemon.answer(ServerMessage::GitStatus {
            project: PROJECT,
            session: None,
            branch: Some("main".to_owned()),
            summary: None,
            changes: vec![GitChange {
                path: path.to_owned(),
                old_path: None,
                staged: None,
                unstaged: Some(GitChangeKind::Modified),
            }],
            truncated: false,
        });
        let handle = daemon.handle();
        let (_, cx) = open_narrow(&daemon, cx, |_, cx| GitPanel::new(handle, cx));

        let row = SharedString::from(format!("git-changed-{path}"));
        click(cx, row.clone());
        assert_eq!(
            daemon.next_request(),
            Some(ClientMessage::GitDiff {
                project: PROJECT,
                session: None,
                path: path.to_owned(),
                staged: false,
            })
        );
        daemon.answer(ServerMessage::GitDiff {
            project: PROJECT,
            session: None,
            path: path.to_owned(),
            staged: false,
            text: "@@ -1 +1 @@\n-old\n+new\n".to_owned(),
            truncated: false,
        });
        assert_fit(cx, [row.into(), "git-close-diff".into()]);
        click(cx, "git-close-diff");
        assert!(!is_shown(cx, "git-close-diff"));
    }
}
