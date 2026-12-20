//! Source-control view of a project: which files git reports as changed and the diff of each.
//!
//! The daemon runs the system `git` in the project root (never a client-chosen directory) and
//! parses its machine-readable output. Only what git itself sees is reported: tracked changes
//! and untracked files, never ignored ones. Paths are relative to the project root even when
//! the root is a subdirectory of the repository, and a client path is validated the same way
//! as for the filesystem RPC (no `..`, no absolute paths, nothing resolving outside the root).

use std::{
    io::Read,
    path::{Component, Path},
    process::{Command, Stdio},
};

use trm_proto::{GitChange, GitChangeKind, MAX_GIT_CHANGES, MAX_GIT_DIFF, ProtocolError};

use crate::files;

/// What `status` returns.
pub struct Status {
    pub branch: Option<String>,
    pub changes: Vec<GitChange>,
    pub truncated: bool,
}

fn failed(reason: impl Into<String>) -> ProtocolError {
    ProtocolError::GitFailed {
        reason: reason.into(),
    }
}

/// `git` in `root`, never prompting and never taking the index lock a user's own git may need.
fn git(root: &str) -> Command {
    let mut command = Command::new("git");
    command
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(root)
        .stdin(Stdio::null())
        .stderr(Stdio::piped());
    command.env("GIT_TERMINAL_PROMPT", "0");
    command.env("LC_ALL", "C");
    command
}

/// Runs `command` and returns at most `limit` bytes of stdout, whether it was cut, and the
/// exit status. A cut command is killed: nobody is reading it any more.
fn capture(
    mut command: Command,
    limit: usize,
) -> Result<(Vec<u8>, bool, Option<i32>, String), ProtocolError> {
    let mut child = command
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| failed(format!("cannot run git: {e}")))?;
    let (Some(stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(failed("git has no output pipes"));
    };
    let mut out = Vec::new();
    stdout
        .take(limit as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|e| failed(e.to_string()))?;
    let truncated = out.len() > limit;
    if truncated {
        out.truncate(limit);
        // Already dying or dead is fine; the goal is only to stop it.
        let _ = child.kill();
    }
    let mut message = String::new();
    // Capped: a cut git may have written a lot of noise.
    let _ = stderr.by_ref().take(4096).read_to_string(&mut message);
    let status = child.wait().map_err(|e| failed(e.to_string()))?;
    Ok((
        out,
        truncated,
        if truncated { Some(0) } else { status.code() },
        message.trim().to_owned(),
    ))
}

/// The path of `root` inside its repository ("sub/dir/"), or `NotAGitRepository`.
fn prefix(root: &str) -> Result<String, ProtocolError> {
    let mut command = git(root);
    command.args(["rev-parse", "--show-prefix"]);
    let (out, _, code, message) = capture(command, 4096)?;
    match code {
        Some(0) => Ok(String::from_utf8_lossy(&out).trim_end().to_owned()),
        _ if message.contains("not a git repository") => Err(ProtocolError::NotAGitRepository {
            root: root.to_owned(),
        }),
        _ => Err(failed(message)),
    }
}

pub fn status(root: &str) -> Result<Status, ProtocolError> {
    let prefix = prefix(root)?;
    let mut command = git(root);
    command.args([
        "status",
        "--porcelain=v2",
        "--branch",
        "-z",
        "--untracked-files=all",
        "--",
        ".",
    ]);
    // Room for the cap plus headers; each record is short.
    let (out, cut, code, message) = capture(command, 8 * 1024 * 1024)?;
    if code != Some(0) {
        return Err(failed(message));
    }
    let mut status = parse_status(&String::from_utf8_lossy(&out), &prefix)?;
    status.truncated |= cut;
    Ok(status)
}

fn kind(letter: char) -> Option<GitChangeKind> {
    match letter {
        'M' => Some(GitChangeKind::Modified),
        'A' => Some(GitChangeKind::Added),
        'D' => Some(GitChangeKind::Deleted),
        'R' => Some(GitChangeKind::Renamed),
        'C' => Some(GitChangeKind::Copied),
        'T' => Some(GitChangeKind::TypeChanged),
        'U' => Some(GitChangeKind::Conflicted),
        _ => None,
    }
}

fn strip<'a>(path: &'a str, prefix: &str) -> &'a str {
    path.strip_prefix(prefix).unwrap_or(path)
}

/// Parses `git status --porcelain=v2 --branch -z` output.
pub fn parse_status(text: &str, prefix: &str) -> Result<Status, ProtocolError> {
    let mut branch = None;
    let mut changes = Vec::new();
    let mut truncated = false;
    let mut records = text.split('\0').filter(|r| !r.is_empty());
    while let Some(record) = records.next() {
        if let Some(head) = record.strip_prefix("# branch.head ") {
            branch = (head != "(detached)").then(|| head.to_owned());
            continue;
        }
        if record.starts_with('#') {
            continue;
        }
        let bad = || failed(format!("unexpected status record {record:?}"));
        let (path, old_path, staged, unstaged) = match record.split_at_checked(2) {
            Some(("1 ", rest)) => {
                let mut fields = rest.splitn(8, ' ');
                let xy = fields.next().ok_or_else(bad)?;
                let path = fields.nth(6).ok_or_else(bad)?;
                let (x, y) = xy_of(xy).ok_or_else(bad)?;
                (path, None, kind(x), kind(y))
            }
            Some(("2 ", rest)) => {
                let mut fields = rest.splitn(9, ' ');
                let xy = fields.next().ok_or_else(bad)?;
                let path = fields.nth(7).ok_or_else(bad)?;
                let (x, y) = xy_of(xy).ok_or_else(bad)?;
                // The original path is the next NUL-separated record.
                let old = records.next().ok_or_else(bad)?;
                (path, Some(old), kind(x), kind(y))
            }
            Some(("u ", rest)) => {
                let mut fields = rest.splitn(10, ' ');
                let path = fields.nth(9).ok_or_else(bad)?;
                (
                    path,
                    None,
                    Some(GitChangeKind::Conflicted),
                    Some(GitChangeKind::Conflicted),
                )
            }
            Some(("? ", path)) => (path, None, None, Some(GitChangeKind::Untracked)),
            _ => return Err(bad()),
        };
        if changes.len() >= MAX_GIT_CHANGES {
            truncated = true;
            break;
        }
        changes.push(GitChange {
            path: strip(path, prefix).to_owned(),
            old_path: old_path.map(|p| strip(p, prefix).to_owned()),
            staged,
            unstaged,
        });
    }
    changes.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Status {
        branch,
        changes,
        truncated,
    })
}

fn xy_of(xy: &str) -> Option<(char, char)> {
    let mut chars = xy.chars();
    Some((chars.next()?, chars.next()?))
}

/// What `diff` returns.
pub struct Diff {
    pub text: String,
    pub truncated: bool,
}

/// A client path that cannot leave the root. Unlike the filesystem RPC it may name a file
/// that no longer exists (a deletion), so it is checked by its shape, and by resolution only
/// where the file is read from disk.
fn check_shape(relative: &str) -> Result<(), ProtocolError> {
    let outside = || ProtocolError::PathOutsideProject {
        path: relative.to_owned(),
    };
    if relative.is_empty() || relative.contains('\0') {
        return Err(outside());
    }
    for component in Path::new(relative).components() {
        match component {
            Component::Normal(_) | Component::CurDir => {}
            _ => return Err(outside()),
        }
    }
    Ok(())
}

pub fn diff(root: &str, relative: &str, staged: bool) -> Result<Diff, ProtocolError> {
    check_shape(relative)?;
    prefix(root)?;

    let mut tracked = git(root);
    tracked.args(["ls-files", "--error-unmatch", "--", relative]);
    let (_, _, code, _) = capture(tracked, 4096)?;
    let is_tracked = code == Some(0);

    let mut command = git(root);
    if is_tracked || staged {
        command.args(["diff", "--no-color", "--no-ext-diff", "--no-textconv", "-M"]);
        if staged {
            command.arg("--cached");
        }
        command.args(["--", relative]);
    } else {
        // Untracked: show the whole file as added. The file is read by git itself, so it must
        // resolve inside the project first (a symlinked directory could lead anywhere).
        files::resolve(root, relative)?;
        command.args([
            "diff",
            "--no-index",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--",
            "/dev/null",
            relative,
        ]);
    }
    let (out, truncated, code, message) = capture(command, MAX_GIT_DIFF)?;
    // `--no-index` exits 1 when the files differ, which is the normal case there.
    match code {
        Some(0) | Some(1) => Ok(Diff {
            text: String::from_utf8_lossy(&out).into_owned(),
            truncated,
        }),
        _ => Err(failed(message)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn parses_every_record_kind() -> TestResult {
        let text = concat!(
            "# branch.oid abc\0# branch.head main\0# branch.upstream origin/main\0",
            "1 .M N... 100644 100644 100644 aaa bbb src/lib.rs\0",
            "1 A. N... 000000 100644 100644 000 bbb new file.txt\0",
            "1 MD N... 100644 100644 000000 aaa bbb both.rs\0",
            "2 R. N... 100644 100644 100644 aaa bbb R100 renamed.rs\0old name.rs\0",
            "u UU N... 100644 100644 100644 100644 aaa bbb ccc conflict.rs\0",
            "? untracked/deep/file.txt\0",
        );
        let status = parse_status(text, "")?;
        assert_eq!(status.branch.as_deref(), Some("main"));
        assert!(!status.truncated);
        let by_path = |p: &str| status.changes.iter().find(|c| c.path == p);

        let lib = by_path("src/lib.rs").ok_or("lib")?;
        assert_eq!(
            (lib.staged, lib.unstaged),
            (None, Some(GitChangeKind::Modified))
        );
        let new = by_path("new file.txt").ok_or("new")?;
        assert_eq!(
            (new.staged, new.unstaged),
            (Some(GitChangeKind::Added), None)
        );
        let both = by_path("both.rs").ok_or("both")?;
        assert_eq!(
            (both.staged, both.unstaged),
            (Some(GitChangeKind::Modified), Some(GitChangeKind::Deleted))
        );
        let renamed = by_path("renamed.rs").ok_or("renamed")?;
        assert_eq!(renamed.staged, Some(GitChangeKind::Renamed));
        assert_eq!(renamed.old_path.as_deref(), Some("old name.rs"));
        let conflict = by_path("conflict.rs").ok_or("conflict")?;
        assert_eq!(conflict.staged, Some(GitChangeKind::Conflicted));
        let untracked = by_path("untracked/deep/file.txt").ok_or("untracked")?;
        assert_eq!(
            (untracked.staged, untracked.unstaged),
            (None, Some(GitChangeKind::Untracked))
        );
        Ok(())
    }

    #[test]
    fn paths_are_relative_to_the_project_root_inside_the_repo() -> TestResult {
        let text = "1 .M N... 100644 100644 100644 a b app/src/x.rs\0? app/new.txt\0";
        let status = parse_status(text, "app/")?;
        let paths: Vec<&str> = status.changes.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(paths, ["new.txt", "src/x.rs"]);
        Ok(())
    }

    #[test]
    fn a_detached_head_has_no_branch_and_garbage_is_an_error() -> TestResult {
        let status = parse_status("# branch.head (detached)\0", "")?;
        assert_eq!(status.branch, None);
        assert!(parse_status("what is this\0", "").is_err());
        Ok(())
    }

    #[test]
    fn the_list_is_capped() -> TestResult {
        let mut text = String::new();
        for n in 0..MAX_GIT_CHANGES + 5 {
            text.push_str(&format!("? f{n}\0"));
        }
        let status = parse_status(&text, "")?;
        assert_eq!(status.changes.len(), MAX_GIT_CHANGES);
        assert!(status.truncated);
        Ok(())
    }

    #[test]
    fn diff_paths_cannot_leave_the_root() {
        for bad in ["", "..", "../x", "a/../../x", "/etc/passwd", "a\0b"] {
            assert!(
                matches!(
                    check_shape(bad),
                    Err(ProtocolError::PathOutsideProject { .. })
                ),
                "{bad:?}"
            );
        }
        assert!(check_shape("src/lib.rs").is_ok());
        assert!(check_shape("./src/lib.rs").is_ok());
    }
}
