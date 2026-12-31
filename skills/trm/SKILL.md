---
name: trm
description: >-
  Use this skill when the user asks to open a pane, column or tab with an agent (claude, agy/antigravity, opencode) or
  a shell, to hand a task to another agent in its own pane, to read, wait for, type into or close another trm pane, or
  to manage trm tabs, projects, scheduled jobs (crons), templates or worktrees, with the global `trm` CLI. Triggers:
  "abre un pane", "en esta tab", "en otro tab", "lanza un claude con este prompt", "open a pane with trm". Never use
  tmux, screen or wt.exe for this.
---

# Panes with `trm`

`trm` is the user's terminal. `trm open` starts an agent or a shell in a new pane and prints the pane's id.
**Never use `tmux`, `screen` or `wt.exe` instead**, even if they are installed: the user would not see the result.

## Open an agent

Always pass the model and the effort. Unless the user names others, use exactly these:

| Agent | Command |
| :--- | :--- |
| Claude (the default agent) | `trm open claude - --model sonnet --effort medium` |
| Antigravity | `trm open agy - --model gemini-helium-medium` |
| OpenCode | `trm open opencode -` (takes no model or effort) |

For `agy` the effort is part of the model's name: `agy models` lists them.

Pass the prompt on stdin with a quoted heredoc, so that the shell changes nothing in it:

```bash
trm open claude - --model sonnet --effort medium --name flota-tests <<'EOF_PROMPT'
Run the front-end typecheck and fix what it reports.
Do not commit or push.
EOF_PROMPT
```

- **Where:** a column in the current tab by default ("en esta tab"). Add `--new-tab` only if the user asks for a new or
  another tab.
- **Folder:** the project's root by default. If you work in a git worktree of the project, add `--cwd .`.
- **`--name`:** a short name for the task, so that the user can tell the panes apart.
- **`--mode`** (`auto`, `accept-edits`, `plan`): only if the user asks for it. Without it the agent asks the user for
  its permissions in its own pane.

## Write the prompt

The new agent knows nothing of this conversation. "Point 1" means nothing to it: write out what that point is. Include
the goal, the paths and ids it needs, how to check the result, and every limit the user set (no commits, no pushes, no
writes to external services). Do not add tasks the user did not ask for.

## Open a shell

`trm open shell "cargo test"` types the command into a new shell; `trm open shell` opens an empty one.

## Follow a pane

`PANE` is the id that `trm open` printed, a name, `project/name`, or `@self`.

| Command | Use |
| :--- | :--- |
| `trm ls` | List the panes and what runs in them |
| `trm read PANE --scrollback 200` | Its screen as text |
| `trm wait PANE --agent --timeout 600` | Until its agent stops; prints `idle` or `waiting-approval`. Exit code 4 is a timeout |
| `trm wait PANE --idle 5 --timeout 600` | Until it prints nothing for 5 s, for a shell |
| `trm send PANE "text" --enter` | Type into it |
| `trm send PANE "text" --prompt` | Submit a prompt safely (bracketed paste + Enter; refuses open dialogs and drafts) |

After opening a pane, tell the user its id and what you asked the agent, and stop there. Wait for it or read it only if
the user wants its result. Type only into panes you opened, unless the user names another.

## Everything else

`trm agent`, `trm tab`, `trm project`, `trm cron`, `trm template` and `trm worktree` manage the rest; `trm usage` shows
the plan limits left. `ls` commands take `--json`. See `trm --help` and `trm COMMAND --help`.

- **Agent in its own worktree:** `trm open claude - --cwd "$(trm worktree add NAME)" ...`.
- **Another project:** `trm open ... --project PROJECT` opens a new tab in it.
- **`close`, `rm`, `cron kill` and `template save`** need `--yes` here if they end or replace something. Without it
  they only print what would happen. Add it only if the user asked for that action on that target, or for panes you opened.
- **`trm cron add`, `edit`, `run`** leave agents working on their own: only if the user asks.

## If it fails

- **`@self only works inside a trm pane`:** this session runs outside trm. Find the project in `trm project ls` and add
  `--project PROJECT`.
- **`cannot reach the trm daemon`:** trm is not running. Tell the user; do not fall back to another terminal.
- **`pane N is not running`:** the daemon restarted and no trm window is connected. Tell the user to open trm.
- **Anything else:** see `trm open --help`.
