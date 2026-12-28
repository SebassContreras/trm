# Security checklist (`trm`)

Read when the change touches FS or git RPCs, subprocesses, sockets or transport, hooks, cron, SQLite, `unsafe` or dependencies. Report only concrete, verified issues.

## 1. Project-root confinement
- Client paths go through `files::resolve` (`crates/trm-daemon/src/files.rs`): reject `..` and absolute paths, canonicalize, then compare with the canonical root.
- Reads check the opened file again, because the path may be swapped for a symlink after the check. New file operations keep that second check.
- Cron artifacts go through `resolve_artifact_path` (`cron/mod.rs`); pane directories through `git::validate_pane_cwd`.
- Project folders are deleted only through `delete_project_folder` (`serve.rs`): `validate_folder_delete_target` first, then the OS trash. `remove_dir_all` is only for run folders the daemon created.

## 2. Subprocess and shell injection
- Arguments are passed as an argv list. A value placed inside a shell string goes through `shell_quote`.
- `git`: client values come after `--` or are validated first (`validate_worktree_name` rejects a leading `-`). Diffs keep `--no-ext-diff --no-textconv`, so repository config cannot run programs.
- SSH (`crates/trm-ui/src/transport.rs`): hosts pass `validate_ssh_host`, `cmd.exe` arguments pass `validate_cmd_arg`, and each auth mode keeps its options: a key via WSL uses `BatchMode=yes` and `StrictHostKeyChecking=yes`; a password or a direct key uses `StrictHostKeyChecking=ask`, answered through `askpass.rs`; a password also keeps `-F none`. Never `no` or `accept-new`.
- `wslpath -u` takes a raw client path: keep it a single argument, never part of a shell string. `explorer.exe` opens only paths the daemon confined and translated (`resolve_artifact_path`, then `wslpath -w`).

## 3. Socket, protocol and session identity
- The socket directory is `0700` (`ensure_private_parent`) and the socket `0600`. No TCP listener.
- `Hello` is validated before any other frame. Lengths and counts from the wire are checked against the `MAX_*` limits of `trm-proto` before allocating.
- Hook and status-line messages must carry the pane's `TRM_SESSION_TOKEN`. Processes that outlive a pane drop the pane variables (`leave_pane`).
- Channels and buffers fed by PTY output or clients stay bounded.

## 4. Secrets and sensitive data
- No real tokens, keys or passwords in source, tests or fixtures.
- No `TRM_SESSION_TOKEN`, PTY content, prompts or environment dumps in logs and error messages.
- The database and cron logs are created `0600`, cron run folders `0700`. No `.db`, `.sock` or `.env` file is committed.
- User-global agent config (`~/.claude/`, `~/.gemini/`, `~/.codex/`, `~/.config/opencode/`) is only read, never written.

## 5. SQLite and `unsafe`
- Values are bound with `params!`; `format!` never puts client text into SQL.
- Every `unsafe` block has a `// SAFETY:` comment that holds. Code in `pre_exec` makes only async-signal-safe calls and does not allocate.

## 6. Dependencies
- New crates are justified, maintained and declared in `[workspace.dependencies]`; `gpui-kit` stays pinned with `=`.
- A `Cargo.lock` change matches a `Cargo.toml` change. Look at new `build.rs` scripts and proc macros. Suggest `cargo-deny` for advisories.

## Severity
Same scale as the skill:
- `critical`: escape from the project root, command injection, access for another user or host, or a live secret committed. Blocks approval.
- `major`: a protection above is removed or missing, but exploiting it needs local access or an unlikely precondition.
- `minor`: hardening.
