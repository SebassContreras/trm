//! Shared compact git & worktree indicator strip rendered identically in pane headers,
//! agent cards, and the Source Control panel header.
//!
//! Visual grammar (Style A — Sobrio):
//! - Worktree pill (`wt:<name>`, amber) appears only when inside a secondary worktree.
//! - Default branch (`main` / `master` / `origin/HEAD`) stays quiet muted text; non-default
//!   branches get a blue pill, detached HEAD gets a coral `(sha)` pill.
//! - Status counters appear only when non-zero: dirty (`●N`, amber), stash (`st:N`, violet),
//!   ahead (`↑N`, green), behind (`↓N`, coral), or `local` when the branch has no upstream.

use gpui_kit::{
    Div,
    component::{Sizable as _, tag::Tag},
    div,
    prelude::{ParentElement as _, Styled as _},
    px, rgb,
};
use trm_proto::PaneGitInfo;

use crate::{
    FONT_FAMILY,
    theme::{
        AHEAD_COLOR, BEHIND_COLOR, BORDER_COLOR, BRANCH_BG, BRANCH_BORDER, BRANCH_FG, DETACHED_BG,
        DETACHED_BORDER, DETACHED_FG, DIRTY_COLOR, SIDEBAR_COLOR, STASH_COLOR, TEXT_MUTED,
        WORKTREE_BG, WORKTREE_BORDER, WORKTREE_FG,
    },
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchBadge {
    Default(String),
    Other(String),
    Detached(String),
}

/// Pure, unit-testable projection of `PaneGitInfo` into visible visual tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StripTokens {
    pub worktree: Option<String>,
    pub branch: BranchBadge,
    pub dirty: Option<u32>,
    pub stash: Option<u32>,
    pub local_only: bool,
    pub ahead: Option<u32>,
    pub behind: Option<u32>,
}

pub fn tokens_for(info: &PaneGitInfo) -> StripTokens {
    let branch = match info.branch.as_deref() {
        Some(name) if info.is_non_default_branch() => BranchBadge::Other(name.to_owned()),
        Some(name) => BranchBadge::Default(name.to_owned()),
        None => {
            let label = match info.detached_oid.as_deref() {
                Some(sha) => format!("({sha})"),
                None => "(detached)".to_owned(),
            };
            BranchBadge::Detached(label)
        }
    };
    StripTokens {
        worktree: info.worktree.clone(),
        branch,
        dirty: (info.dirty_count > 0).then_some(info.dirty_count),
        stash: (info.stash > 0).then_some(info.stash),
        local_only: !info.has_upstream && info.branch.is_some(),
        ahead: (info.has_upstream && info.ahead > 0).then_some(info.ahead),
        behind: (info.has_upstream && info.behind > 0).then_some(info.behind),
    }
}

/// Renders the compact horizontal git/worktree strip on a single line.
pub fn render_git_strip(info: &PaneGitInfo) -> Div {
    render_git_strip_inner(info, false)
}

/// Renders the git/worktree strip with wrapping enabled for narrow containers
/// such as dockable agent cards.
pub fn render_git_strip_wrapped(info: &PaneGitInfo) -> Div {
    render_git_strip_inner(info, true)
}

/// A one-line label with a border, low enough for the header of a pane.
pub fn pill(background: u32, text: u32, border: u32) -> Tag {
    Tag::custom(rgb(background).into(), rgb(text).into(), rgb(border).into())
        .xsmall()
        .flex_none()
        .max_w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .whitespace_nowrap()
        .h(px(16.0))
        .px(px(5.0))
        .py(px(0.0))
}

fn render_git_strip_inner(info: &PaneGitInfo, wrap: bool) -> Div {
    let tokens = tokens_for(info);

    let mut row = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .min_w(px(0.0))
        .font_family(FONT_FAMILY)
        .text_size(px(11.0));

    row = if wrap {
        row.flex_wrap()
    } else {
        row.overflow_hidden().whitespace_nowrap()
    };

    if let Some(wt) = tokens.worktree {
        let pill = pill(WORKTREE_BG, WORKTREE_FG, WORKTREE_BORDER);
        row = row.child(pill.child(format!("wt:{wt}")));
    }

    row = match tokens.branch {
        BranchBadge::Default(name) => row.child(
            div()
                .max_w_full()
                .min_w(px(0.0))
                .truncate()
                .text_color(rgb(TEXT_MUTED))
                .child(name),
        ),
        BranchBadge::Other(name) => {
            row.child(pill(BRANCH_BG, BRANCH_FG, BRANCH_BORDER).child(name))
        }
        BranchBadge::Detached(label) => {
            row.child(pill(DETACHED_BG, DETACHED_FG, DETACHED_BORDER).child(label))
        }
    };

    if let Some(count) = tokens.dirty {
        row = row.child(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(3.0))
                .text_color(rgb(DIRTY_COLOR))
                .child(
                    div()
                        .flex_none()
                        .size(px(6.0))
                        .rounded(px(3.0))
                        .bg(rgb(DIRTY_COLOR)),
                )
                .child(count.to_string()),
        );
    }

    if let Some(stash) = tokens.stash {
        row = row.child(
            div()
                .flex_none()
                .text_color(rgb(STASH_COLOR))
                .child(format!("st:{stash}")),
        );
    }

    if tokens.local_only {
        let pill = pill(SIDEBAR_COLOR, TEXT_MUTED, BORDER_COLOR);
        row = row.child(pill.child("local"));
    }

    if let Some(ahead) = tokens.ahead {
        row = row.child(
            div()
                .flex_none()
                .text_color(rgb(AHEAD_COLOR))
                .child(format!("↑{ahead}")),
        );
    }

    if let Some(behind) = tokens.behind {
        row = row.child(
            div()
                .flex_none()
                .text_color(rgb(BEHIND_COLOR))
                .child(format!("↓{behind}")),
        );
    }

    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_main_in_primary_worktree_stays_quiet() {
        let info = PaneGitInfo {
            cwd: "/repo".to_owned(),
            toplevel: "/repo".to_owned(),
            worktree: None,
            branch: Some("main".to_owned()),
            detached_oid: None,
            default_branch: Some("main".to_owned()),
            dirty_count: 0,
            stash: 0,
            has_upstream: true,
            ahead: 0,
            behind: 0,
        };
        let t = tokens_for(&info);
        assert_eq!(t.worktree, None);
        assert_eq!(t.branch, BranchBadge::Default("main".to_owned()));
        assert_eq!(t.dirty, None);
        assert_eq!(t.stash, None);
        assert!(!t.local_only);
        assert_eq!(t.ahead, None);
        assert_eq!(t.behind, None);
    }

    #[test]
    fn secondary_worktree_and_diverged_branch_surface_all_signals() {
        let info = PaneGitInfo {
            cwd: "/repo-wt/fix-auth".to_owned(),
            toplevel: "/repo-wt/fix-auth".to_owned(),
            worktree: Some("fix-auth".to_owned()),
            branch: Some("fix/login".to_owned()),
            detached_oid: None,
            default_branch: Some("main".to_owned()),
            dirty_count: 4,
            stash: 2,
            has_upstream: true,
            ahead: 3,
            behind: 1,
        };
        let t = tokens_for(&info);
        assert_eq!(t.worktree.as_deref(), Some("fix-auth"));
        assert_eq!(t.branch, BranchBadge::Other("fix/login".to_owned()));
        assert_eq!(t.dirty, Some(4));
        assert_eq!(t.stash, Some(2));
        assert!(!t.local_only);
        assert_eq!(t.ahead, Some(3));
        assert_eq!(t.behind, Some(1));
    }

    #[test]
    fn detached_head_and_local_branch_format_distinctly() {
        let detached = PaneGitInfo {
            branch: None,
            detached_oid: Some("a1b2c3d".to_owned()),
            has_upstream: false,
            ..PaneGitInfo::default()
        };
        let dt = tokens_for(&detached);
        assert_eq!(dt.branch, BranchBadge::Detached("(a1b2c3d)".to_owned()));
        assert!(!dt.local_only);

        let local = PaneGitInfo {
            branch: Some("feat/local".to_owned()),
            default_branch: Some("main".to_owned()),
            has_upstream: false,
            ..PaneGitInfo::default()
        };
        let lt = tokens_for(&local);
        assert_eq!(lt.branch, BranchBadge::Other("feat/local".to_owned()));
        assert!(lt.local_only);
    }
}
