//! What the source-control panel shows: git's changed files grouped like VS Code ("Staged
//! Changes" and "Changes") and a diff split into styled lines. Pure, so it is unit tested.

use trm_proto::{GitChange, GitChangeKind, PaneGitInfo, ProjectId, SessionId};

use crate::theme;

/// What the daemon last said about a project's repository (or a focused pane's worktree).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitView {
    NotARepository,
    Repo {
        branch: Option<String>,
        summary: Option<Box<PaneGitInfo>>,
        changes: Vec<GitChange>,
        truncated: bool,
    },
}

/// A diff being shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffView {
    pub project: ProjectId,
    pub session: Option<SessionId>,
    pub path: String,
    pub staged: bool,
    pub text: String,
    pub truncated: bool,
}

/// One row of a section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeRow {
    pub path: String,
    pub kind: GitChangeKind,
    /// Which side a click opens: the index against HEAD, or the working tree.
    pub staged: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Sections {
    pub staged: Vec<ChangeRow>,
    /// Working-tree changes, untracked files included.
    pub unstaged: Vec<ChangeRow>,
}

/// A file with both staged and unstaged changes appears in both sections, as in VS Code.
pub fn sections(changes: &[GitChange]) -> Sections {
    let mut out = Sections::default();
    for change in changes {
        if let Some(kind) = change.staged {
            out.staged.push(ChangeRow {
                path: change.path.clone(),
                kind,
                staged: true,
            });
        }
        // A conflict is one entry, not one per side.
        if let Some(kind) = change.unstaged
            && !(kind == GitChangeKind::Conflicted && change.staged.is_some())
        {
            out.unstaged.push(ChangeRow {
                path: change.path.clone(),
                kind,
                staged: false,
            });
        }
    }
    out
}

/// The one-letter badge of a change.
pub fn letter(kind: GitChangeKind) -> &'static str {
    match kind {
        GitChangeKind::Modified => "M",
        GitChangeKind::Added => "A",
        GitChangeKind::Deleted => "D",
        GitChangeKind::Renamed => "R",
        GitChangeKind::Copied => "C",
        GitChangeKind::TypeChanged => "T",
        GitChangeKind::Untracked => "U",
        GitChangeKind::Conflicted => "!",
    }
}

pub fn kind_color(kind: GitChangeKind) -> u32 {
    match kind {
        GitChangeKind::Modified | GitChangeKind::TypeChanged => theme::CHANGE_MODIFIED,
        GitChangeKind::Added | GitChangeKind::Untracked => theme::CHANGE_ADDED,
        GitChangeKind::Deleted | GitChangeKind::Conflicted => theme::CHANGE_DELETED,
        GitChangeKind::Renamed | GitChangeKind::Copied => theme::CHANGE_RENAMED,
    }
}

/// The file name and the directory it is in ("" at the root).
pub fn split_path(path: &str) -> (&str, &str) {
    match path.rsplit_once('/') {
        Some((dir, name)) => (name, dir),
        None => (path, ""),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    /// `diff --git`, `index`, `---`, `+++`, mode and rename lines.
    Header,
    Hunk,
    Added,
    Removed,
    Context,
}

/// Classifies each line of a unified diff. Lines starting with `+++`/`---` before the first
/// hunk are headers; inside a hunk they are content (`--- a` could be a removed `-- a`).
pub fn diff_lines(text: &str, max_lines: usize, max_cols: usize) -> Vec<(LineKind, String)> {
    let mut in_hunk = false;
    text.lines()
        .take(max_lines)
        .map(|line| {
            let kind = if line.starts_with("diff ") {
                in_hunk = false;
                LineKind::Header
            } else if line.starts_with("@@") {
                in_hunk = true;
                LineKind::Hunk
            } else if !in_hunk {
                LineKind::Header
            } else if line.starts_with('+') {
                LineKind::Added
            } else if line.starts_with('-') {
                LineKind::Removed
            } else {
                LineKind::Context
            };
            let shown: String = line.replace('\t', "    ").chars().take(max_cols).collect();
            (kind, shown)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(
        path: &str,
        staged: Option<GitChangeKind>,
        unstaged: Option<GitChangeKind>,
    ) -> GitChange {
        GitChange {
            path: path.to_owned(),
            old_path: None,
            staged,
            unstaged,
        }
    }

    #[test]
    fn files_land_in_the_section_of_each_side_that_changed() {
        use GitChangeKind::*;
        let sections = sections(&[
            change("both.rs", Some(Modified), Some(Modified)),
            change("new.rs", Some(Added), None),
            change("edit.rs", None, Some(Modified)),
            change("fresh.rs", None, Some(Untracked)),
            change("clash.rs", Some(Conflicted), Some(Conflicted)),
        ]);
        let staged: Vec<&str> = sections.staged.iter().map(|r| r.path.as_str()).collect();
        let unstaged: Vec<&str> = sections.unstaged.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(staged, ["both.rs", "new.rs", "clash.rs"]);
        assert_eq!(unstaged, ["both.rs", "edit.rs", "fresh.rs"]);
        assert!(sections.staged.iter().all(|r| r.staged));
        assert!(sections.unstaged.iter().all(|r| !r.staged));
    }

    #[test]
    fn badges_and_paths_read_like_a_source_control_view() {
        assert_eq!(letter(GitChangeKind::Modified), "M");
        assert_eq!(letter(GitChangeKind::Untracked), "U");
        assert_eq!(split_path("a/b/c.rs"), ("c.rs", "a/b"));
        assert_eq!(split_path("c.rs"), ("c.rs", ""));
    }

    #[test]
    fn diff_lines_are_classified_and_a_dashed_line_in_a_hunk_is_content() {
        let text = "diff --git a/f b/f\nindex 1..2 100644\n--- a/f\n+++ b/f\n@@ -1,3 +1,3 @@\n keep\n-old\n+new\n--- not a header\n";
        let kinds: Vec<LineKind> = diff_lines(text, 100, 100)
            .into_iter()
            .map(|l| l.0)
            .collect();
        assert_eq!(
            kinds,
            [
                LineKind::Header,
                LineKind::Header,
                LineKind::Header,
                LineKind::Header,
                LineKind::Hunk,
                LineKind::Context,
                LineKind::Removed,
                LineKind::Added,
                LineKind::Removed,
            ]
        );
    }

    #[test]
    fn long_diffs_and_lines_are_cut() {
        let text = "@@ -1 +1 @@\n+abcdefghij\n+second\n+third\n";
        let lines = diff_lines(text, 2, 5);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1].1, "+abcd");
    }
}
