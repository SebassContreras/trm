//! The panel docked on the right edge: scheduled jobs (and, later, the file manager).
//! A child of the root module so it can read the view's private state.

use gpui_kit::{
    Context, Div, div,
    prelude::{
        InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _, Styled as _,
    },
    px, rgb,
};
use trm_proto::{CronJobInfo, CronMode, CronRunInfo, CronRunStatus, FsKind, ProjectId};

use super::{
    BAR_COLOR, FOCUS_COLOR, FONT_FAMILY, MouseButton, MouseDownEvent, SIDEBAR_COLOR,
    TAB_ACTIVE_COLOR, TAB_BAR_HEIGHT, TEXT_COLOR, TerminalView,
};
use crate::{
    changes::{self, GitView, LineKind},
    cron::{relative, run_line},
    files::{self, human_size, preview_lines},
    processes_panel::{self, RowKind, Target},
};

pub const DOCK_WIDTH: f32 = 340.0;
/// Runs listed under the jobs.
const RUNS_SHOWN: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dock {
    Cron,
    Files,
    Git,
    Processes,
}

impl Dock {
    pub fn title(self) -> &'static str {
        match self {
            Dock::Cron => "SCHEDULED JOBS",
            Dock::Files => "FILES",
            Dock::Git => "SOURCE CONTROL",
            Dock::Processes => "PROCESSES",
        }
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn run_color(status: CronRunStatus) -> u32 {
    match status {
        CronRunStatus::Running => 0x3b82f6,
        CronRunStatus::Succeeded => 0x22c55e,
        CronRunStatus::Failed => 0xef4444,
        CronRunStatus::Skipped => 0x888888,
    }
}

fn small_button(label: &'static str) -> Div {
    div()
        .flex_none()
        .px(px(6.0))
        .h(px(20.0))
        .flex()
        .items_center()
        .text_size(px(11.0))
        .text_color(rgb(TEXT_COLOR))
        .bg(rgb(BAR_COLOR))
        .cursor_pointer()
        .child(label)
}

impl TerminalView {
    /// The docked panel, framed with its title.
    pub(super) fn dock_panel(&self, dock: Dock, cx: &mut Context<Self>) -> Div {
        let body = match dock {
            Dock::Cron => self.cron_panel(cx),
            Dock::Files => self.files_panel(cx),
            Dock::Git => self.git_panel(cx),
            Dock::Processes => self.processes_panel(cx),
        };
        div()
            .flex_none()
            .w(px(DOCK_WIDTH))
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(SIDEBAR_COLOR))
            .child(
                div()
                    .flex_none()
                    .h(px(TAB_BAR_HEIGHT))
                    .px(px(12.0))
                    .flex()
                    .items_center()
                    .text_size(px(11.0))
                    .text_color(rgb(TEXT_COLOR))
                    .child(dock.title()),
            )
            .child(body)
    }

    fn cron_panel(&self, cx: &mut Context<Self>) -> Div {
        let (project, jobs, runs): (Option<ProjectId>, Vec<CronJobInfo>, Vec<CronRunInfo>) =
            self.handle.read(|m| {
                let project = m.active_tab_info().map(|t| t.project);
                let jobs = m
                    .cron_jobs
                    .iter()
                    .filter(|j| Some(j.project) == project)
                    .cloned()
                    .collect();
                (project, jobs, m.cron_runs.clone())
            });
        let now = unix_now();
        let selected = self
            .cron_selected
            .filter(|id| jobs.iter().any(|j| j.id == *id));

        let job_rows: Vec<Div> = jobs
            .iter()
            .map(|job| {
                let id = job.id;
                let mode = match job.mode {
                    CronMode::Background => "background",
                    CronMode::PersistentPane => "pane",
                };
                let when = match (job.enabled, job.next_run) {
                    (true, Some(next)) => format!("next {}", relative(now, next)),
                    _ => "disabled".to_owned(),
                };
                let is_selected = selected == Some(id);
                div()
                    .flex_none()
                    .px(px(12.0))
                    .py(px(6.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .bg(rgb(if is_selected {
                        TAB_ACTIVE_COLOR
                    } else {
                        SIDEBAR_COLOR
                    }))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                            this.cron_selected = Some(id);
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(rgb(if job.enabled {
                                        0xffffff
                                    } else {
                                        TEXT_COLOR
                                    }))
                                    .child(job.name.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(TEXT_COLOR))
                                    .child(format!("{} · {mode} · {when}", job.schedule)),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .flex_row()
                            .gap(px(4.0))
                            .child(
                                small_button(if job.enabled { "on" } else { "off" }).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                        this.handle.cron_toggle(id);
                                        cx.stop_propagation();
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(small_button("x").on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                    this.handle.cron_delete(id);
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )),
                    )
            })
            .collect();

        let shown_runs: Vec<&CronRunInfo> = runs
            .iter()
            .filter(|r| match selected {
                Some(id) => r.job == id,
                None => jobs.iter().any(|j| j.id == r.job),
            })
            .take(RUNS_SHOWN)
            .collect();
        let run_rows: Vec<Div> = shown_runs
            .into_iter()
            .map(|run| {
                let pane = run.pane;
                let row = div()
                    .flex_none()
                    .px(px(12.0))
                    .py(px(3.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(11.0))
                    .text_color(rgb(TEXT_COLOR))
                    .child(
                        div()
                            .flex_none()
                            .size(px(7.0))
                            .rounded_full()
                            .bg(rgb(run_color(run.status))),
                    )
                    .child(div().overflow_hidden().child(run_line(run, now)));
                match pane {
                    Some(pane) => row.cursor_pointer().on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                            this.handle.show_pane(pane);
                            cx.notify();
                        }),
                    ),
                    None => row,
                }
            })
            .collect();

        let heading = |text: &'static str| {
            div()
                .flex_none()
                .px(px(12.0))
                .pt(px(10.0))
                .pb(px(4.0))
                .text_size(px(11.0))
                .text_color(rgb(FOCUS_COLOR))
                .child(text)
        };
        let empty = |text: &'static str| {
            div()
                .px(px(12.0))
                .py(px(4.0))
                .text_size(px(12.0))
                .text_color(rgb(TEXT_COLOR))
                .child(text)
        };

        let zone = self
            .handle
            .read(|m| m.timezone.clone())
            .unwrap_or_else(|| "…".to_owned());
        let mut body = div().flex_1().flex().flex_col().overflow_hidden().child(
            div()
                .flex_none()
                .px(px(12.0))
                .py(px(6.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(small_button("+ new job").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                        this.open_cron_form(project);
                        cx.notify();
                    }),
                ))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(TEXT_COLOR))
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                this.open_timezone_form();
                                cx.notify();
                            }),
                        )
                        .child(format!("daily times in {zone} · change")),
                ),
        );
        body = if job_rows.is_empty() {
            body.child(empty("No jobs in this project yet."))
        } else {
            body.child(heading("JOBS")).children(job_rows)
        };
        body = body.child(heading("RECENT RUNS"));
        if run_rows.is_empty() {
            body.child(empty("Nothing has run yet."))
        } else {
            body.children(run_rows)
        }
    }

    fn files_panel(&self, cx: &mut Context<Self>) -> Div {
        let message = |text: &'static str| {
            div()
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
                            .text_color(rgb(0x666666))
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

        let mut panel = div().flex_1().flex().flex_col().overflow_hidden().child(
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

    fn git_panel(&self, cx: &mut Context<Self>) -> Div {
        let message = |text: String| {
            div()
                .px(px(12.0))
                .py(px(8.0))
                .text_size(px(12.0))
                .text_color(rgb(TEXT_COLOR))
                .child(text)
        };
        let Some(project) = self.handle.read(|m| m.active_tab_info().map(|t| t.project)) else {
            return message("Open a project to see its changes.".to_owned());
        };
        let (view, diff) = self.handle.read(|m| {
            (
                m.git
                    .clone()
                    .filter(|(p, _)| *p == project)
                    .map(|(_, view)| view),
                m.git_diff.clone().filter(|d| d.project == project),
            )
        });
        let (branch, change_list, truncated) = match view {
            None => return message("Reading git…".to_owned()),
            Some(GitView::NotARepository) => {
                return message("This project is not in a git repository.".to_owned());
            }
            Some(GitView::Repo {
                branch,
                changes,
                truncated,
            }) => (branch, changes, truncated),
        };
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
                                this.handle.git_diff(project, path.clone(), staged);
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

        let title = match &branch {
            Some(name) => format!("on {name}"),
            None => "detached HEAD".to_owned(),
        };
        let mut list = div().id("git-changes").flex_1().overflow_y_scroll().child(
            div()
                .flex_none()
                .px(px(12.0))
                .py(px(6.0))
                .text_size(px(11.0))
                .text_color(rgb(TEXT_COLOR))
                .child(title),
        );
        if sections.staged.is_empty() && sections.unstaged.is_empty() {
            list = list.child(message("No changes.".to_owned()));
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
            list = list.child(message("… more files not shown".to_owned()));
        }

        let mut panel = div()
            .flex_1()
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

    fn processes_panel(&self, cx: &mut Context<Self>) -> Div {
        let (processes, cron_jobs, cron_runs, projects) = self.handle.read(|m| {
            (
                m.processes.clone(),
                m.cron_jobs.clone(),
                m.cron_runs.clone(),
                m.projects.clone(),
            )
        });
        let now = unix_now();
        let filter_projects = processes_panel::project_names(&processes, &cron_jobs, &projects);
        let rows = processes_panel::build_rows(
            &processes,
            &cron_jobs,
            &cron_runs,
            &projects,
            self.processes.project_filter.as_deref(),
            self.processes.oldest_first,
        );
        let filter_label = match &self.processes.project_filter {
            Some(name) => format!("Project: {name}"),
            None => "Project: All".to_owned(),
        };
        let sort_label = if self.processes.oldest_first {
            "Age: oldest"
        } else {
            "Age: newest"
        };
        let selected_count = self
            .processes
            .selected
            .iter()
            .filter(|t| rows.iter().any(|r| &r.target == *t))
            .count();
        let confirm_msg = if self.processes.confirming_bulk {
            processes_panel::bulk_confirm_message(&self.processes.selected, &rows)
        } else {
            None
        };

        let mut toolbar = div()
            .flex_none()
            .px(px(12.0))
            .py(px(6.0))
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(6.0))
            .items_center()
            .child(
                div()
                    .flex_none()
                    .px(px(6.0))
                    .h(px(20.0))
                    .flex()
                    .items_center()
                    .text_size(px(11.0))
                    .text_color(rgb(TEXT_COLOR))
                    .bg(rgb(BAR_COLOR))
                    .cursor_pointer()
                    .child(filter_label)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                            this.processes.cycle_project_filter(&filter_projects);
                            cx.notify();
                        }),
                    ),
            )
            .child(
                small_button(sort_label).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                        this.processes.toggle_sort();
                        cx.notify();
                    }),
                ),
            )
            .child(small_button("Refresh").on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                    this.handle.refresh();
                    cx.notify();
                }),
            ));

        if selected_count > 0 && confirm_msg.is_none() {
            let label = format!("Kill selected ({selected_count})");
            toolbar = toolbar.child(
                div()
                    .flex_none()
                    .px(px(6.0))
                    .h(px(20.0))
                    .flex()
                    .items_center()
                    .text_size(px(11.0))
                    .text_color(rgb(0xffffff))
                    .bg(rgb(super::DANGER_COLOR))
                    .cursor_pointer()
                    .child(label)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                            this.processes.confirming_bulk = true;
                            cx.notify();
                        }),
                    ),
            );
        }

        let mut panel = div()
            .flex_1()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(toolbar);

        if let Some(msg) = confirm_msg {
            let targets: Vec<Target> = rows
                .iter()
                .filter(|r| self.processes.selected.contains(&r.target))
                .map(|r| r.target)
                .collect();
            panel = panel.child(
                div()
                    .flex_none()
                    .px(px(12.0))
                    .py(px(6.0))
                    .bg(rgb(BAR_COLOR))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(div().text_size(px(12.0)).text_color(rgb(0xffffff)).child(msg))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex_none()
                                    .px(px(6.0))
                                    .h(px(20.0))
                                    .flex()
                                    .items_center()
                                    .text_size(px(11.0))
                                    .text_color(rgb(0xffffff))
                                    .bg(rgb(super::DANGER_COLOR))
                                    .cursor_pointer()
                                    .child("Confirm")
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                            this.handle.kill_targets(&targets);
                                            this.processes.selected.clear();
                                            this.processes.confirming_bulk = false;
                                            cx.notify();
                                        }),
                                    ),
                            )
                            .child(small_button("Cancel").on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                    this.processes.confirming_bulk = false;
                                    cx.notify();
                                }),
                            )),
                    ),
            );
        }

        if rows.is_empty() {
            return panel.child(
                div()
                    .px(px(12.0))
                    .py(px(12.0))
                    .text_size(px(12.0))
                    .text_color(rgb(TEXT_COLOR))
                    .child("nothing running"),
            );
        }

        let row_divs: Vec<Div> = rows
            .into_iter()
            .map(|row| {
                let target = row.target;
                let is_selected = self.processes.selected.contains(&target);
                let action_label = row.action_label();
                let is_stuck = row.is_stuck();

                let (title, subtitle) = match &row.kind {
                    RowKind::Session { info } => {
                        let age = processes_panel::age_label(info.started, now);
                        let agent_tag = info
                            .agent
                            .map(|a| format!(" · {}", processes_panel::agent_label(a)))
                            .unwrap_or_default();
                        let state_tag = if is_stuck { " · STUCK" } else { "" };
                        let title = format!("{}{agent_tag}{state_tag}", info.pane_name);
                        let cmd = info
                            .foreground_cmd
                            .as_deref()
                            .map(|c| format!(" · {c}"))
                            .unwrap_or_default();
                        let subtitle = format!(
                            "pid {} · {}/{} · {}{cmd}",
                            info.pid, row.project, info.tab, age
                        );
                        (title, subtitle)
                    }
                    RowKind::CronRun { run, job_name } => {
                        let age = processes_panel::age_label(run.started, now);
                        let title = format!("{job_name} · cron run");
                        let subtitle = format!("{} · running · {age}", row.project);
                        (title, subtitle)
                    }
                    RowKind::CronJob { job } => {
                        let state = if job.enabled { "enabled" } else { "disabled" };
                        let title = format!("{} · cron job", job.name);
                        let subtitle = format!("{} · {} · {state}", row.project, job.schedule);
                        (title, subtitle)
                    }
                };

                div()
                    .flex_none()
                    .px(px(12.0))
                    .py(px(6.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .bg(rgb(if is_selected {
                        TAB_ACTIVE_COLOR
                    } else {
                        SIDEBAR_COLOR
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .overflow_hidden()
                            .child(
                                small_button(if is_selected { "[x]" } else { "[ ]" }).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                        this.processes.toggle_select(target);
                                        cx.stop_propagation();
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(rgb(if is_stuck {
                                                0xef4444
                                            } else {
                                                0xffffff
                                            }))
                                            .child(title),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(rgb(TEXT_COLOR))
                                            .child(subtitle),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px(px(6.0))
                            .h(px(20.0))
                            .flex()
                            .items_center()
                            .text_size(px(11.0))
                            .text_color(rgb(0xffffff))
                            .bg(rgb(if is_stuck {
                                super::DANGER_COLOR
                            } else {
                                BAR_COLOR
                            }))
                            .cursor_pointer()
                            .child(action_label)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                    match target {
                                        Target::Session(id) => this.handle.kill_session(id),
                                        Target::CronRun(id) => this.handle.kill_cron_run(id),
                                        Target::CronJob(id) => this.handle.cron_delete(id),
                                    }
                                    this.processes.selected.remove(&target);
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            ),
                    )
            })
            .collect();

        panel.child(
            div()
                .id("processes-list")
                .flex_1()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .children(row_divs),
        )
    }
}
