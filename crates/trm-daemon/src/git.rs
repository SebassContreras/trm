//! Source-control view and efficient daemon-side git/worktree engine.
//!
//! The daemon runs the system `git` (`--no-optional-locks`, never prompting) directly in a
//! project or worktree directory. Repository metadata (toplevel, worktree identity, default
//! branch) is discovered purely via filesystem reads on `.git` without spawning extra git
//! processes; live status (`branch`, `ahead`/`behind`, `stash`, `dirty_count`) comes from a
//! single `git status --porcelain=v2 --branch --show-stash -z` invocation.

use std::{
    fs,
    io::{self, Read},
    os::unix::process::CommandExt,
    path::{Component, Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{Receiver, sync_channel},
    thread,
    time::{Duration, Instant},
};

use rustix::process::{Pid, Signal, kill_process_group};

use trm_proto::{
    GitChange, GitChangeKind, MAX_GIT_CHANGES, MAX_GIT_DIFF, MAX_NAME_LEN, PaneGitInfo,
    ProtocolError, WorktreeInfo,
};

use crate::files;

/// What `status` returns for the Source Control panel.
pub struct Status {
    pub branch: Option<String>,
    pub summary: Option<PaneGitInfo>,
    pub changes: Vec<GitChange>,
    pub truncated: bool,
}

/// Pure-filesystem repository metadata discovered from `.git` (zero subprocesses).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoMeta {
    pub toplevel: PathBuf,
    pub git_dir: PathBuf,
    pub git_common_dir: PathBuf,
    /// Secondary worktree name (basename of `toplevel`), or `None` for the primary worktree.
    pub worktree: Option<String>,
    /// Default branch from `refs/remotes/origin/HEAD` (fallback `main` / `master`).
    pub default_branch: Option<String>,
}

fn failed(reason: impl Into<String>) -> ProtocolError {
    ProtocolError::GitFailed {
        reason: reason.into(),
    }
}

/// `git` in `root`, never prompting and never taking the index lock a user's own git may need.
/// It runs on its own in any folder a pane visits, so a repository must not choose a program
/// for it (`core.fsmonitor`), and paths from clients are names, never patterns such as `:/`.
fn git(root: &str) -> Command {
    let mut command = Command::new("git");
    command
        .args(["--no-optional-locks", "--literal-pathspecs"])
        .args(["-c", "core.fsmonitor=false"])
        .arg("-C")
        .arg(root)
        .stdin(Stdio::null())
        .stderr(Stdio::piped());
    command.env("GIT_TERMINAL_PROMPT", "0");
    command.env("LC_ALL", "C");
    command
}

/// How long a local git command may take. One hangs on a dead network mount, for instance.
const LOCAL_LIMIT: Duration = Duration::from_secs(30);

/// How long git may take to talk to a remote or to check out a whole worktree.
const SLOW_LIMIT: Duration = Duration::from_secs(120);

/// Sends the first `limit` bytes of `source`, then reads the rest so its writer never waits.
pub(crate) fn read_in_background(
    mut source: impl Read + Send + 'static,
    limit: u64,
) -> Receiver<io::Result<Vec<u8>>> {
    let (send, receive) = sync_channel(1);
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let read = source.by_ref().take(limit).read_to_end(&mut bytes);
        // Nobody waits for it after a timeout.
        let _ = send.send(read.map(|_| bytes));
        let _ = io::copy(&mut source, &mut io::sink());
    });
    receive
}

/// Kills git and its helpers (`ssh`, filters), which share its process group. Also for any other
/// child started in a group of its own.
pub(crate) fn kill_group(child: &mut Child) {
    if let Some(group) = i32::try_from(child.id()).ok().and_then(Pid::from_raw) {
        // Already dead is fine.
        let _ = kill_process_group(group, Signal::KILL);
    }
}

/// Runs `command` for at most [`LOCAL_LIMIT`]; see [`capture_within`].
fn capture(
    command: Command,
    limit: usize,
) -> Result<(Vec<u8>, bool, Option<i32>, String), ProtocolError> {
    capture_within(command, limit, LOCAL_LIMIT)
}

/// Runs `command` and returns at most `limit` bytes of stdout, whether it was cut, the exit
/// status and the start of stderr. It is killed when it is cut, as nobody is reading it any
/// more, and when it takes longer than `time`, which is an error.
fn capture_within(
    mut command: Command,
    limit: usize,
    time: Duration,
) -> Result<(Vec<u8>, bool, Option<i32>, String), ProtocolError> {
    let deadline = Instant::now() + time;
    command.stdout(Stdio::piped()).process_group(0);
    let mut child = command.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ProtocolError::NotAGitRepository {
                root: String::new(),
            }
        } else {
            failed(format!("cannot run git: {e}"))
        }
    })?;
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(failed("git has no output pipes"));
    };
    let stdout = read_in_background(stdout, limit as u64 + 1);
    let stderr = read_in_background(stderr, 4096);
    let finished = finish(&mut child, &stdout, &stderr, limit, deadline);
    if finished.is_err() {
        kill_group(&mut child);
        // Reaps it. Killed, it ends at once unless the kernel holds it on a dead mount.
        thread::spawn(move || child.wait());
    }
    finished
}

/// Collects the output and exit status of a running git until `deadline`.
fn finish(
    child: &mut Child,
    stdout: &Receiver<io::Result<Vec<u8>>>,
    stderr: &Receiver<io::Result<Vec<u8>>>,
    limit: usize,
    deadline: Instant,
) -> Result<(Vec<u8>, bool, Option<i32>, String), ProtocolError> {
    let too_slow = || failed("git took too long and was stopped");
    let next = |output: &Receiver<io::Result<Vec<u8>>>| {
        output
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| too_slow())?
            .map_err(|e| failed(e.to_string()))
    };
    let mut out = next(stdout)?;
    let truncated = out.len() > limit;
    if truncated {
        out.truncate(limit);
        kill_group(child);
    }
    let message = next(stderr)?;
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| failed(e.to_string()))? {
            break status;
        }
        if Instant::now() >= deadline {
            return Err(too_slow());
        }
        thread::sleep(Duration::from_millis(1));
    };
    Ok((
        out,
        truncated,
        if truncated { Some(0) } else { status.code() },
        String::from_utf8_lossy(&message).trim().to_owned(),
    ))
}

/// Walks up from `cwd` looking for `.git` (directory or worktree pointer file) without spawning
/// any subprocesses. Returns `None` if `cwd` is not inside a git work tree.
pub fn discover_repo(cwd: &Path) -> Option<RepoMeta> {
    let start = fs::canonicalize(cwd).ok()?;
    for dir in start.ancestors() {
        let dot_git = dir.join(".git");
        let meta = match fs::metadata(&dot_git) {
            Ok(m) => m,
            Err(_) => continue,
        };
        let (git_dir, git_common_dir) = if meta.is_dir() {
            let gd = fs::canonicalize(&dot_git).ok()?;
            (gd.clone(), gd)
        } else if meta.is_file() {
            let content = fs::read_to_string(&dot_git).ok()?;
            let raw = content
                .lines()
                .next()?
                .strip_prefix("gitdir:")?
                .trim();
            let resolved = if Path::new(raw).is_absolute() {
                PathBuf::from(raw)
            } else {
                dir.join(raw)
            };
            let gd = fs::canonicalize(&resolved).ok()?;
            let common_file = gd.join("commondir");
            let gc = if let Ok(rel) = fs::read_to_string(&common_file) {
                let rel = rel.trim();
                let cand = if Path::new(rel).is_absolute() {
                    PathBuf::from(rel)
                } else {
                    gd.join(rel)
                };
                fs::canonicalize(&cand).unwrap_or_else(|_| gd.clone())
            } else {
                gd.clone()
            };
            (gd, gc)
        } else {
            continue;
        };

        let toplevel = dir.to_path_buf();
        let worktree = if git_dir != git_common_dir {
            toplevel
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
        } else {
            None
        };
        let default_branch = read_default_branch(&git_common_dir);
        return Some(RepoMeta {
            toplevel,
            git_dir,
            git_common_dir,
            worktree,
            default_branch,
        });
    }
    None
}

/// Reads the repository's default branch directly from `git_common_dir` with zero subprocesses.
fn read_default_branch(git_common_dir: &Path) -> Option<String> {
    if let Ok(head) = fs::read_to_string(git_common_dir.join("refs/remotes/origin/HEAD"))
        && let Some(branch) = head
            .trim()
            .strip_prefix("ref: refs/remotes/origin/")
            .filter(|s| !s.is_empty())
    {
        return Some(branch.to_owned());
    }
    for candidate in ["main", "master"] {
        if git_common_dir.join("refs/heads").join(candidate).is_file() {
            return Some(candidate.to_owned());
        }
    }
    if let Ok(packed) = fs::read_to_string(git_common_dir.join("packed-refs")) {
        for candidate in ["main", "master"] {
            let needle = format!(" refs/heads/{candidate}");
            if packed.lines().any(|l| l.ends_with(&needle)) {
                return Some(candidate.to_owned());
            }
        }
    }
    None
}

/// Fast single-command git summary for a pane's working directory (used by the daemon monitor).
/// Returns `None` if `cwd` is not inside a git work tree or if git fails transiently.
pub fn pane_summary(cwd: &Path) -> Option<PaneGitInfo> {
    let meta = discover_repo(cwd)?;
    let toplevel_str = meta.toplevel.to_string_lossy().into_owned();
    let cwd_str = fs::canonicalize(cwd)
        .unwrap_or_else(|_| cwd.to_path_buf())
        .to_string_lossy()
        .into_owned();
    let mut command = git(&toplevel_str);
    command.args([
        "status",
        "--porcelain=v2",
        "--branch",
        "--show-stash",
        "-z",
        "--untracked-files=all",
    ]);
    let (out, _cut, code, _message) = capture(command, 8 * 1024 * 1024).ok()?;
    if code != Some(0) {
        return None;
    }
    let parsed = parse_status(&String::from_utf8_lossy(&out), "").ok()?;
    Some(PaneGitInfo {
        cwd: cwd_str,
        toplevel: toplevel_str,
        worktree: meta.worktree,
        branch: parsed.branch,
        detached_oid: parsed.detached_oid,
        default_branch: meta.default_branch,
        dirty_count: parsed.dirty_count,
        stash: parsed.stash,
        has_upstream: parsed.has_upstream,
        ahead: parsed.ahead,
        behind: parsed.behind,
    })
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
    let meta = discover_repo(Path::new(root));
    let mut command = git(root);
    command.args([
        "status",
        "--porcelain=v2",
        "--branch",
        "--show-stash",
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
    let mut parsed = parse_status(&String::from_utf8_lossy(&out), &prefix)?;
    parsed.truncated |= cut;
    let summary = meta.map(|m| {
        let toplevel = m.toplevel.to_string_lossy().into_owned();
        let cwd = fs::canonicalize(root)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| root.to_owned());
        PaneGitInfo {
            cwd,
            toplevel,
            worktree: m.worktree,
            branch: parsed.branch.clone(),
            detached_oid: parsed.detached_oid.clone(),
            default_branch: m.default_branch,
            dirty_count: parsed.dirty_count,
            stash: parsed.stash,
            has_upstream: parsed.has_upstream,
            ahead: parsed.ahead,
            behind: parsed.behind,
        }
    });
    Ok(Status {
        branch: parsed.branch,
        summary,
        changes: parsed.changes,
        truncated: parsed.truncated,
    })
}

/// Runs `git fetch --prune` in `root` to refresh upstream ahead/behind counts.
pub fn fetch(root: &str) -> Result<(), ProtocolError> {
    prefix(root)?;
    let mut command = git(root);
    command.args(["fetch", "--prune"]);
    let (_, _, code, message) = capture_within(command, 64 * 1024, SLOW_LIMIT)?;
    if code == Some(0) {
        Ok(())
    } else {
        Err(failed(if message.is_empty() {
            "git fetch failed".to_owned()
        } else {
            message
        }))
    }
}

/// Lists all non-bare worktrees of the git repository containing `root`.
pub fn list_worktrees(root: &str) -> Result<Vec<WorktreeInfo>, ProtocolError> {
    prefix(root)?;
    let mut command = git(root);
    command.args(["worktree", "list", "--porcelain"]);
    let (out, _, code, message) = capture(command, 1024 * 1024)?;
    if code != Some(0) {
        return Err(failed(message));
    }
    Ok(parse_worktrees(&String::from_utf8_lossy(&out)))
}

/// Parses `git worktree list --porcelain` output.
pub fn parse_worktrees(text: &str) -> Vec<WorktreeInfo> {
    let mut worktrees = Vec::new();
    let mut path: Option<String> = None;
    let mut branch: Option<String> = None;
    let mut bare = false;

    let flush = |worktrees: &mut Vec<WorktreeInfo>,
                 path: &mut Option<String>,
                 branch: &mut Option<String>,
                 bare: &mut bool| {
        if let Some(p) = path.take()
            && !*bare
        {
            let canonical = fs::canonicalize(&p)
                .map(|c| c.to_string_lossy().into_owned())
                .unwrap_or(p);
            let is_main = worktrees.is_empty();
            let name = if is_main {
                "principal".to_owned()
            } else {
                Path::new(&canonical)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| canonical.clone())
            };
            worktrees.push(WorktreeInfo {
                path: canonical,
                name,
                branch: branch.take(),
                is_main,
            });
        } else {
            *branch = None;
        }
        *bare = false;
    };

    for line in text.lines() {
        if line.trim().is_empty() {
            flush(&mut worktrees, &mut path, &mut branch, &mut bare);
            continue;
        }
        if let Some(rest) = line.strip_prefix("worktree ") {
            flush(&mut worktrees, &mut path, &mut branch, &mut bare);
            path = Some(rest.to_owned());
        } else if let Some(rest) = line.strip_prefix("branch ") {
            branch = Some(
                rest.strip_prefix("refs/heads/")
                    .unwrap_or(rest)
                    .to_owned(),
            );
        } else if line == "detached" {
            branch = None;
        } else if line == "bare" {
            bare = true;
        }
    }
    flush(&mut worktrees, &mut path, &mut branch, &mut bare);
    worktrees
}

/// Validates a worktree / branch name requested by a client.
pub fn validate_worktree_name(raw: &str) -> Result<String, ProtocolError> {
    let name = raw.trim();
    let bad = |reason: &str| ProtocolError::InvalidWorktree {
        reason: reason.to_owned(),
    };
    if name.is_empty() || name.chars().count() > MAX_NAME_LEN {
        return Err(bad("name must be 1 to 64 characters"));
    }
    if name.starts_with('-')
        || name.starts_with('.')
        || name.starts_with('/')
        || name.ends_with('.')
        || name.ends_with('/')
        || name.ends_with(".lock")
        || name.contains("..")
        || name.contains("//")
        || name.contains("@{")
    {
        return Err(bad("name contains an invalid git branch sequence"));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
    {
        return Err(bad("name may only contain letters, digits, '.', '_', '-', '/'"));
    }
    Ok(name.to_owned())
}

/// Creates a sibling linked worktree under `<main_parent>/<main_name>-wt/<folder>` for `name`.
/// Reuses an existing local branch if `name` already exists, otherwise creates `-b <name>`.
pub fn create_worktree(root: &str, raw_name: &str) -> Result<WorktreeInfo, ProtocolError> {
    let branch_name = validate_worktree_name(raw_name)?;
    let worktrees = list_worktrees(root)?;
    let main = worktrees
        .first()
        .ok_or_else(|| ProtocolError::NotAGitRepository {
            root: root.to_owned(),
        })?;
    let main_path = Path::new(&main.path);
    let main_parent = main_path.parent().ok_or_else(|| ProtocolError::InvalidWorktree {
        reason: "cannot determine parent directory of repository".to_owned(),
    })?;
    let main_base = main_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ProtocolError::InvalidWorktree {
            reason: "cannot determine repository directory name".to_owned(),
        })?;

    let wt_root = main_parent.join(format!("{main_base}-wt"));
    let folder = branch_name.replace('/', "-");
    if folder.is_empty() || folder == "." || folder == ".." {
        return Err(ProtocolError::InvalidWorktree {
            reason: "invalid worktree folder name".to_owned(),
        });
    }
    let target = wt_root.join(&folder);
    if target.exists() {
        return Err(ProtocolError::InvalidWorktree {
            reason: format!("worktree directory already exists: {}", target.display()),
        });
    }
    fs::create_dir_all(&wt_root).map_err(|e| ProtocolError::InvalidWorktree {
        reason: format!("cannot create worktree container: {e}"),
    })?;

    // Check if local branch already exists.
    let mut check = git(&main.path);
    check.args([
        "rev-parse",
        "--verify",
        "--quiet",
        &format!("refs/heads/{branch_name}"),
    ]);
    let (_, _, exists_code, _) = capture(check, 256)?;
    let branch_exists = exists_code == Some(0);

    let target_str = target.to_string_lossy().into_owned();
    let mut add = git(&main.path);
    add.args(["worktree", "add"]);
    if branch_exists {
        add.args(["--", &target_str, &branch_name]);
    } else {
        add.args(["-b", &branch_name, "--", &target_str]);
    }
    let (_, _, code, message) = capture_within(add, 64 * 1024, SLOW_LIMIT)?;
    if code != Some(0) {
        return Err(ProtocolError::InvalidWorktree {
            reason: if message.is_empty() {
                "git worktree add failed".to_owned()
            } else {
                message
            },
        });
    }

    let canonical = fs::canonicalize(&target)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or(target_str);
    Ok(WorktreeInfo {
        path: canonical,
        name: folder,
        branch: Some(branch_name),
        is_main: false,
    })
}

/// Validates that `cwd` is either `project_root` or one of its git repository's worktrees.
pub fn validate_pane_cwd(project_root: &str, cwd: &str) -> Result<String, ProtocolError> {
    let canonical_root = fs::canonicalize(project_root).map_err(|e| ProtocolError::InvalidRoot {
        root: format!("{project_root}: {e}"),
    })?;
    let canonical_cwd = fs::canonicalize(cwd).map_err(|_| ProtocolError::InvalidWorktree {
        reason: format!("directory does not exist: {cwd}"),
    })?;
    if !canonical_cwd.is_dir() {
        return Err(ProtocolError::InvalidWorktree {
            reason: format!("not a directory: {cwd}"),
        });
    }
    if canonical_cwd == canonical_root {
        return Ok(canonical_cwd.to_string_lossy().into_owned());
    }
    let worktrees = list_worktrees(project_root)?;
    let allowed = worktrees
        .iter()
        .any(|wt| Path::new(&wt.path) == canonical_cwd || canonical_cwd.starts_with(&wt.path));
    if allowed {
        Ok(canonical_cwd.to_string_lossy().into_owned())
    } else {
        Err(ProtocolError::PathOutsideProject {
            path: cwd.to_owned(),
        })
    }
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

struct ParsedStatus {
    branch: Option<String>,
    detached_oid: Option<String>,
    has_upstream: bool,
    ahead: u32,
    behind: u32,
    stash: u32,
    dirty_count: u32,
    changes: Vec<GitChange>,
    truncated: bool,
}

/// Parses `git status --porcelain=v2 --branch --show-stash -z` output.
fn parse_status(text: &str, prefix: &str) -> Result<ParsedStatus, ProtocolError> {
    let mut branch = None;
    let mut oid = None;
    let mut has_upstream = false;
    let mut ahead = 0u32;
    let mut behind = 0u32;
    let mut stash = 0u32;
    let mut changes = Vec::new();
    let mut truncated = false;
    let mut records = text.split('\0').filter(|r| !r.is_empty());
    while let Some(record) = records.next() {
        if let Some(raw_oid) = record.strip_prefix("# branch.oid ") {
            if raw_oid != "(initial)" && !raw_oid.is_empty() {
                oid = Some(raw_oid.chars().take(7).collect());
            }
            continue;
        }
        if let Some(head) = record.strip_prefix("# branch.head ") {
            branch = (head != "(detached)").then(|| head.to_owned());
            continue;
        }
        if record.starts_with("# branch.upstream ") {
            has_upstream = true;
            continue;
        }
        if let Some(ab) = record.strip_prefix("# branch.ab ") {
            has_upstream = true;
            let mut parts = ab.split_whitespace();
            if let Some(a) = parts.next().and_then(|s| s.strip_prefix('+')) {
                ahead = a.parse::<u32>().unwrap_or(0);
            }
            if let Some(b) = parts.next().and_then(|s| s.strip_prefix('-')) {
                behind = b.parse::<u32>().unwrap_or(0);
            }
            continue;
        }
        if let Some(st) = record.strip_prefix("# stash ") {
            stash = st.trim().parse::<u32>().unwrap_or(0);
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
    let dirty_count = u32::try_from(changes.len()).unwrap_or(u32::MAX);
    let detached_oid = if branch.is_none() { oid } else { None };
    Ok(ParsedStatus {
        branch,
        detached_oid,
        has_upstream,
        ahead,
        behind,
        stash,
        dirty_count,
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

    fn sh(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]).stderr(Stdio::piped());
        command
    }

    #[test]
    fn a_git_that_hangs_is_stopped_with_its_helpers() -> TestResult {
        let dir = tempfile::tempdir()?;
        let pid_file = dir.path().join("pid");
        let script = format!("sleep 300 & echo $! > '{}'; wait", pid_file.display());
        let started = Instant::now();
        let reply = capture_within(sh(&script), 1024, Duration::from_millis(500));
        assert!(matches!(reply, Err(ProtocolError::GitFailed { .. })), "{reply:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
        let stat = format!("/proc/{}/stat", fs::read_to_string(&pid_file)?.trim());
        while fs::read_to_string(&stat).is_ok_and(|s| !s.contains(") Z ")) {
            assert!(started.elapsed() < Duration::from_secs(5), "the helper is alive");
            thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }

    #[test]
    fn a_git_that_writes_a_lot_to_stderr_does_not_block() -> TestResult {
        let script = "head -c 1000000 /dev/zero | tr '\\0' e >&2; echo done; exit 3";
        let (out, cut, code, message) = capture_within(sh(script), 1024, Duration::from_secs(10))?;
        assert_eq!((out.as_slice(), cut, code), (&b"done\n"[..], false, Some(3)));
        assert_eq!(message.len(), 4096);
        Ok(())
    }

    #[test]
    fn parses_every_record_kind_and_headers() -> TestResult {
        let text = concat!(
            "# branch.oid abcdef1234567890\0",
            "# branch.head main\0",
            "# branch.upstream origin/main\0",
            "# branch.ab +3 -2\0",
            "# stash 4\0",
            "1 .M N... 100644 100644 100644 aaa bbb src/lib.rs\0",
            "1 A. N... 000000 100644 100644 000 bbb new file.txt\0",
            "1 MD N... 100644 100644 000000 aaa bbb both.rs\0",
            "2 R. N... 100644 100644 100644 aaa bbb R100 renamed.rs\0old name.rs\0",
            "u UU N... 100644 100644 100644 100644 aaa bbb ccc conflict.rs\0",
            "? untracked/deep/file.txt\0",
        );
        let status = parse_status(text, "")?;
        assert_eq!(status.branch.as_deref(), Some("main"));
        assert_eq!(status.detached_oid, None);
        assert!(status.has_upstream);
        assert_eq!(status.ahead, 3);
        assert_eq!(status.behind, 2);
        assert_eq!(status.stash, 4);
        assert_eq!(status.dirty_count, 6);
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
    fn a_detached_head_captures_short_oid_and_garbage_is_an_error() -> TestResult {
        let status = parse_status("# branch.oid 1234567890abcdef\0# branch.head (detached)\0", "")?;
        assert_eq!(status.branch, None);
        assert_eq!(status.detached_oid.as_deref(), Some("1234567"));
        assert!(!status.has_upstream);
        assert!(parse_status("what is this\0", "").is_err());
        Ok(())
    }

    #[test]
    fn parses_worktree_porcelain_output() {
        let raw = "\
worktree /repo
HEAD 1111111
branch refs/heads/main

worktree /repo-wt/fix-auth
HEAD 2222222
branch refs/heads/fix/auth

worktree /repo-wt/detached-one
HEAD 3333333
detached
";
        let list = parse_worktrees(raw);
        assert_eq!(list.len(), 3);
        assert!(list[0].is_main);
        assert_eq!(list[0].name, "principal");
        assert_eq!(list[0].branch.as_deref(), Some("main"));
        assert!(!list[1].is_main);
        assert_eq!(list[1].name, "fix-auth");
        assert_eq!(list[1].branch.as_deref(), Some("fix/auth"));
        assert_eq!(list[2].name, "detached-one");
        assert_eq!(list[2].branch, None);
    }

    #[test]
    fn missing_git_binary_maps_to_not_a_git_repository() {
        let cmd = Command::new("trm-definitely-missing-git-binary-12345");
        let err = capture(cmd, 1024);
        assert!(matches!(err, Err(ProtocolError::NotAGitRepository { .. })));
    }

    #[test]
    fn validates_worktree_names() {
        assert!(validate_worktree_name("feat/login-2").is_ok());
        assert!(validate_worktree_name("fix_auth.v1").is_ok());
        for bad in ["", " ", "-bad", ".hidden", "../escape", "a//b", "a@{b}", "foo.lock", "bad name"] {
            assert!(validate_worktree_name(bad).is_err(), "{bad:?}");
        }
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
