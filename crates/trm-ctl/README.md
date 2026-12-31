# `trm`: the command line

Controls a running trm from any shell, from inside a pane, or from an agent. It talks to the daemon, so what it does
shows up in the window by itself.

- Install or update it with `cargo install --locked --path crates/trm-ctl --force`. Open shells keep running.
- `trm --help` and `trm COMMAND --help` say the same as the [reference](#reference) below.

## Everyday use

See what is open, and what each agent is doing:

```bash
trm ls
trm usage
```

Give an agent a task in its own pane, wait until it finishes or needs you, and read the result:

```bash
id=$(trm open claude "Fix the failing tests" --model sonnet --name tests)
trm wait "$id" --agent --timeout 600
trm read "$id" --scrollback 200
trm close "$id"
```

Type into a pane, or press keys in it:

```bash
trm send build "cargo test" --enter
trm send build "\x03" --raw
```

Work in a separate git worktree:

```bash
trm open claude --cwd "$(trm worktree add fix-login)" --name fix-login
```

Add a project and open something in it:

```bash
trm project add ~/code/app
trm open shell --project app
```

Schedule a job, try it now and see how it went:

```bash
trm cron add review claude "Review the changes of yesterday" --schedule "weekly mon,thu 09:30" --project app
trm cron run review
trm cron runs review
trm cron log 12
```

Reuse the tabs and panes of a project in another one:

```bash
trm template save --project app
trm template apply --project other
```

## In scripts

- Commands that open or create something print only its id, or its folder for a worktree.
- Commands that list or read take `--json`. Use it to filter, too: the lists have no options for that.
- Times to wait are in seconds.
- Commands that end, delete or replace something ask first; closing a pane or a tab, only if something runs in it. In a
  script they do nothing without `--yes`, and say what they would have done.
- Nothing starts a stopped pane: that would resume the agent in it.

## Changing the commands

Keep them few and simple:

- What a command always needs is an argument, not an option, unless that reads worse (`--schedule`).
- One decision, one option: `--in pane|background`, not `--pane` and `--background`.
- The same name means the same everywhere, and times are in seconds.
- Leave out what `git`, `ls` or an agent's own command line already do.
- Leave to the window what only makes sense there: layout, sizes, and deleting the folder of a project.

To change one:

1. Add or change the command in `src/commands/` and list it in `src/commands/mod.rs`.
2. Update the reference: `TRM_UPDATE_DOCS=1 cargo test -p trm-ctl --test cli_docs`.
3. Fix what the same test, without the variable, reports in the examples above or in `skills/trm/SKILL.md`.

The test fails if a command or an option was added, changed or removed and the documents do not say so. The git hooks
run it before a commit that touches any of them, and before every push.

## Reference

<!-- BEGIN GENERATED REFERENCE: do not edit by hand -->

34 commands.

| Command | What it does |
| :--- | :--- |
| [`trm ls`](#trm-ls) | List every pane and what runs in it. |
| [`trm open`](#trm-open) | Open a pane with an agent or a shell, and print its id. |
| [`trm send`](#trm-send) | Type text into a pane. TEXT of `-` reads stdin. |
| [`trm read`](#trm-read) | Print the current screen of a pane as text. |
| [`trm wait`](#trm-wait) | Block until a condition holds. |
| [`trm close`](#trm-close) | Close a pane and end what runs in it. |
| [`trm tab ls`](#trm-tab-ls) | List every tab. |
| [`trm tab rename`](#trm-tab-rename) | Change the title of a tab. |
| [`trm tab close`](#trm-tab-close) | Close a tab with its panes and end what runs in them. |
| [`trm project ls`](#trm-project-ls) | List the open projects. |
| [`trm project add`](#trm-project-add) | Add a folder as a project, or open again the closed one it had, and print its id. |
| [`trm project close`](#trm-project-close) | End what runs in a project and hide it. `trm project add` opens it again as it was. |
| [`trm project rm`](#trm-project-rm) | Delete the tabs, panes and scheduled jobs of a project. Its folder stays. |
| [`trm cron ls`](#trm-cron-ls) | List the scheduled jobs. |
| [`trm cron add`](#trm-cron-add) | Schedule a job and print its id. |
| [`trm cron edit`](#trm-cron-edit) | Change what is given of a job and keep the rest. |
| [`trm cron enable`](#trm-cron-enable) | Let a job run at its times again. |
| [`trm cron disable`](#trm-cron-disable) | Keep a job without running it. |
| [`trm cron run`](#trm-cron-run) | Run a job now and print the id of the run. |
| [`trm cron rm`](#trm-cron-rm) | Delete a job with its runs. |
| [`trm cron runs`](#trm-cron-runs) | List the latest runs, of one job or of all, and where the files they left are. |
| [`trm cron log`](#trm-cron-log) | Print the output of a background run. |
| [`trm cron kill`](#trm-cron-kill) | Kill a background run. |
| [`trm cron timezone`](#trm-cron-timezone) | Print the time zone of the schedules, or change it to NAME (such as Europe/Madrid). |
| [`trm template show`](#trm-template-show) | Show the saved template. |
| [`trm template save`](#trm-template-save) | Save the tabs and panes of a project as the template. |
| [`trm template apply`](#trm-template-apply) | Open the tabs and panes of the template in a project, next to those it has. |
| [`trm worktree add`](#trm-worktree-add) | Create a worktree with its branch and print its folder, which `trm open --cwd` takes. |
| [`trm agent feed`](#trm-agent-feed) | Subscribe to live agent state transitions without attaching or starting stopped panes. |
| [`trm agent launch`](#trm-agent-launch) | Launch a coding agent in an existing project without attaching. |
| [`trm agent stop`](#trm-agent-stop) | Interrupt or forcefully terminate a running agent session. |
| [`trm usage`](#trm-usage) | Show how much is left of the plan limits of the agents. |
| [`trm hook`](#trm-hook) | Report an agent lifecycle hook event to the daemon (always exits 0). *Internal: the agents call it.* |
| [`trm statusline`](#trm-statusline) | Report agent status-line telemetry to the daemon and optionally wrap an existing command. *Internal: the agents call it.* |

```text
PANE, TAB, PROJECT and JOB are a numeric id, a name or project/name. All but JOB can also be
@self: the pane this command runs in, its tab or its project.
Commands that end or delete something ask first. Without a terminal they need --yes.
Inside a trm pane, TRM_SOCKET and TRM_PANE_ID are already set.

Exit codes: 0 ok, 1 error, 2 usage, 3 not found, 4 timeout.
```

### `trm ls`

List every pane and what runs in it.

```text
trm ls [OPTIONS]
```

| Argument | Meaning |
| :--- | :--- |
| `--json` | Print JSON instead of text. |

### `trm open`

Open a pane with an agent or a shell, and print its id.

```text
trm open [OPTIONS] <PROGRAM> [TEXT]
```

| Argument | Meaning |
| :--- | :--- |
| `PROGRAM` | What runs in the pane. One of `claude`, `agy`, `opencode`, `shell`. |
| `TEXT` | First prompt of the agent, or command typed into the shell. `-` reads stdin. |
| `--at PANE` | Open it as a column of the tab of this pane. Default: `@self`. |
| `--new-tab` | Open it in a new tab. |
| `--project PROJECT` | Open it in a new tab of this project. |
| `--name NAME` | Name of the pane, and title of the new tab. |
| `--cwd DIR` | Folder to start in: the project's root (the default) or a folder of one of its git worktrees. |
| `--model MODEL` | Model of the agent (opencode only takes it in background jobs). |
| `--effort EFFORT` | Reasoning effort of the agent (claude and agy). One of `low`, `medium`, `high`, `xhigh`, `max`. |
| `--mode MODE` | Permission mode of the agent (in a pane, opencode only takes `auto`). One of `standard`, `auto`, `accept-edits`, `plan`. |

### `trm send`

Type text into a pane. TEXT of `-` reads stdin.

```text
trm send [OPTIONS] <PANE> <TEXT>
```

| Argument | Meaning |
| :--- | :--- |
| `PANE` | Pane to type into. |
| `TEXT` | What to type. |
| `--enter` | Press Enter after the text. |
| `--raw` | Expand \\n \\r \\t \\e \\\\ and \\xHH in TEXT, for control keys. |
| `--prompt` | Submit TEXT safely as an agent prompt (bracketed paste + Enter; refuses open dialogs and drafts). |
| `--force` | Override a half-typed draft warning when using --prompt. |

### `trm read`

Print the current screen of a pane as text.

```text
trm read [OPTIONS] <PANE>
```

| Argument | Meaning |
| :--- | :--- |
| `PANE` | Pane to read. |
| `--scrollback LINES` | Include this many lines of scrollback above the screen. Default: `0`. |
| `--json` | Print JSON instead of text. |

### `trm wait`

Block until a condition holds.

```text
trm wait [OPTIONS] <--idle <SECONDS>|--match <REGEX>|--exit|--agent> <PANE>
```

| Argument | Meaning |
| :--- | :--- |
| `PANE` | Pane to wait for. |
| `--idle SECONDS` | The pane printed nothing for this many seconds. |
| `--match REGEX` | The screen (or its last 1000 scrollback lines) matches this regex. |
| `--exit` | The pane's shell ended. |
| `--agent` | The agent finished or needs you; prints which: `idle` or `waiting-approval`. |
| `--timeout SECONDS` | Give up after this many seconds (exit code 4). |

### `trm close`

Close a pane and end what runs in it.

```text
trm close [OPTIONS] <PANE>
```

| Argument | Meaning |
| :--- | :--- |
| `PANE` | Pane to close, or the id of a closed one that `trm ls` still lists. |
| `--yes, -y` | Do it without asking. Needed when there is no terminal to ask on. |

### `trm tab ls`

List every tab.

```text
trm tab ls [OPTIONS]
```

| Argument | Meaning |
| :--- | :--- |
| `--json` | Print JSON instead of text. |

### `trm tab rename`

Change the title of a tab.

```text
trm tab rename [OPTIONS] <TAB> <TITLE>
```

| Argument | Meaning |
| :--- | :--- |
| `TAB` | Tab to rename. |
| `TITLE` | Its new title. |

### `trm tab close`

Close a tab with its panes and end what runs in them.

```text
trm tab close [OPTIONS] <TAB>
```

| Argument | Meaning |
| :--- | :--- |
| `TAB` | Tab to close. |
| `--yes, -y` | Do it without asking. Needed when there is no terminal to ask on. |

### `trm project ls`

List the open projects.

```text
trm project ls [OPTIONS]
```

| Argument | Meaning |
| :--- | :--- |
| `--json` | Print JSON instead of text. |

### `trm project add`

Add a folder as a project, or open again the closed one it had, and print its id.

```text
trm project add [OPTIONS] <DIR>
```

| Argument | Meaning |
| :--- | :--- |
| `DIR` | Folder of the project. |
| `--name NAME` | Name of the project (default: the name of the folder). |

### `trm project close`

End what runs in a project and hide it. `trm project add` opens it again as it was.

```text
trm project close [OPTIONS] <PROJECT>
```

| Argument | Meaning |
| :--- | :--- |
| `PROJECT` | Project to close. |
| `--yes, -y` | Do it without asking. Needed when there is no terminal to ask on. |

### `trm project rm`

Delete the tabs, panes and scheduled jobs of a project. Its folder stays.

```text
trm project rm [OPTIONS] <PROJECT>
```

| Argument | Meaning |
| :--- | :--- |
| `PROJECT` | Project to delete. |
| `--yes, -y` | Do it without asking. Needed when there is no terminal to ask on. |

### `trm cron ls`

List the scheduled jobs.

```text
trm cron ls [OPTIONS]
```

| Argument | Meaning |
| :--- | :--- |
| `--json` | Print JSON instead of text. |

### `trm cron add`

Schedule a job and print its id.

```text
trm cron add [OPTIONS] --schedule <WHEN> <NAME> <PROGRAM> <TEXT>
```

| Argument | Meaning |
| :--- | :--- |
| `NAME` | Name of the job. |
| `PROGRAM` | What the job runs. One of `claude`, `agy`, `opencode`, `shell`. |
| `TEXT` | Prompt of the agent, or command of the shell. `-` reads stdin. |
| `--schedule WHEN` | `every 30m`, `daily 09:30` or `weekly mon,thu 09:30`. |
| `--project PROJECT` | Project to use. Default: `@self`. |
| `--global` | Run it in your home folder, for no project. Only in the background. |
| `--in WHERE` | Where it runs. One of `background`, `pane`. Default: `background`. |
| `--model MODEL` | Model of the agent (opencode only takes it in background jobs). |
| `--effort EFFORT` | Reasoning effort of the agent (claude and agy). One of `low`, `medium`, `high`, `xhigh`, `max`. |
| `--mode MODE` | Permission mode of the agent (in a pane, opencode only takes `auto`). One of `standard`, `auto`, `accept-edits`, `plan`. |

### `trm cron edit`

Change what is given of a job and keep the rest.

```text
trm cron edit [OPTIONS] <JOB>
```

| Argument | Meaning |
| :--- | :--- |
| `JOB` | Job to change. |
| `--name NAME` | Its new name. |
| `--schedule WHEN` | `every 30m`, `daily 09:30` or `weekly mon,thu 09:30`. |
| `--text TEXT` | Prompt of the agent, or command of the shell. `-` reads stdin. |
| `--in WHERE` | Where it runs. One of `background`, `pane`. |
| `--model MODEL` | Model of the agent (opencode only takes it in background jobs). |
| `--effort EFFORT` | Reasoning effort of the agent (claude and agy). One of `low`, `medium`, `high`, `xhigh`, `max`. |
| `--mode MODE` | Permission mode of the agent (in a pane, opencode only takes `auto`). One of `standard`, `auto`, `accept-edits`, `plan`. |

### `trm cron enable`

Let a job run at its times again.

```text
trm cron enable [OPTIONS] <JOB>
```

| Argument | Meaning |
| :--- | :--- |
| `JOB` | Job to enable. |

### `trm cron disable`

Keep a job without running it.

```text
trm cron disable [OPTIONS] <JOB>
```

| Argument | Meaning |
| :--- | :--- |
| `JOB` | Job to disable. |

### `trm cron run`

Run a job now and print the id of the run.

```text
trm cron run [OPTIONS] <JOB>
```

| Argument | Meaning |
| :--- | :--- |
| `JOB` | Job to run. |

### `trm cron rm`

Delete a job with its runs.

```text
trm cron rm [OPTIONS] <JOB>
```

| Argument | Meaning |
| :--- | :--- |
| `JOB` | Job to delete. |
| `--yes, -y` | Do it without asking. Needed when there is no terminal to ask on. |

### `trm cron runs`

List the latest runs, of one job or of all, and where the files they left are.

```text
trm cron runs [OPTIONS] [JOB]
```

| Argument | Meaning |
| :--- | :--- |
| `JOB` | Only the runs of this job. |
| `--limit N` | At most this many runs (200 is the limit). Default: `20`. |
| `--json` | Print JSON instead of text. |

### `trm cron log`

Print the output of a background run.

```text
trm cron log [OPTIONS] <RUN>
```

| Argument | Meaning |
| :--- | :--- |
| `RUN` | Id of the run. |

### `trm cron kill`

Kill a background run.

```text
trm cron kill [OPTIONS] <RUN>
```

| Argument | Meaning |
| :--- | :--- |
| `RUN` | Id of the run. |
| `--yes, -y` | Do it without asking. Needed when there is no terminal to ask on. |

### `trm cron timezone`

Print the time zone of the schedules, or change it to NAME (such as Europe/Madrid).

```text
trm cron timezone [OPTIONS] [NAME]
```

| Argument | Meaning |
| :--- | :--- |
| `NAME` | The new time zone. |

### `trm template show`

Show the saved template.

```text
trm template show [OPTIONS]
```

| Argument | Meaning |
| :--- | :--- |
| `--json` | Print JSON instead of text. |

### `trm template save`

Save the tabs and panes of a project as the template.

```text
trm template save [OPTIONS]
```

| Argument | Meaning |
| :--- | :--- |
| `--project PROJECT` | Project to use. Default: `@self`. |
| `--commands` | Keep the commands the panes were opened with. They may hold secrets. |
| `--yes, -y` | Do it without asking. Needed when there is no terminal to ask on. |

### `trm template apply`

Open the tabs and panes of the template in a project, next to those it has.

```text
trm template apply [OPTIONS]
```

| Argument | Meaning |
| :--- | :--- |
| `--project PROJECT` | Project to use. Default: `@self`. |

### `trm worktree add`

Create a worktree with its branch and print its folder, which `trm open --cwd` takes.

```text
trm worktree add [OPTIONS] <NAME>
```

| Argument | Meaning |
| :--- | :--- |
| `NAME` | Name of the branch. |
| `--project PROJECT` | Project to use. Default: `@self`. |

### `trm agent feed`

Subscribe to live agent state transitions without attaching or starting stopped panes.

```text
trm agent feed [OPTIONS]
```

| Argument | Meaning |
| :--- | :--- |
| `--json` | Print one JSON object per event (NDJSON). |
| `--once` | Print the current snapshot of running agents and exit. |
| `--count N` | Stop after printing this many live events after the initial snapshot. |
| `--timeout SECONDS` | Give up after this many seconds (exit code 4). |

### `trm agent launch`

Launch a coding agent in an existing project without attaching.

```text
trm agent launch [OPTIONS] <AGENT> [PROMPT]
```

| Argument | Meaning |
| :--- | :--- |
| `AGENT` | Coding agent to launch. One of `claude`, `agy`, `opencode`. |
| `PROMPT` | Optional initial prompt for the agent. `-` reads stdin. |
| `--project PROJECT` | Project to use. Default: `@self`. |
| `--tab TAB` | Existing tab in that project to add the pane to; omit to open a new tab. |
| `--name NAME` | Name of the pane, and title of the new tab. |
| `--cwd DIR` | Folder to start in: the project's root (the default) or a folder of one of its git worktrees. |
| `--model MODEL` | Model of the agent (opencode only takes it in background jobs). |
| `--effort EFFORT` | Reasoning effort of the agent (claude and agy). One of `low`, `medium`, `high`, `xhigh`, `max`. |
| `--mode MODE` | Permission mode of the agent (in a pane, opencode only takes `auto`). One of `standard`, `auto`, `accept-edits`, `plan`. |

### `trm agent stop`

Interrupt or forcefully terminate a running agent session.

```text
trm agent stop [OPTIONS] <PANE>
```

| Argument | Meaning |
| :--- | :--- |
| `PANE` | Pane whose running agent should be stopped. |
| `--force` | Force-kill the session and its descendants instead of sending SIGINT. |
| `--yes, -y` | Do it without asking. Needed when there is no terminal to ask on. |

### `trm usage`

Show how much is left of the plan limits of the agents.

```text
trm usage [OPTIONS]
```

| Argument | Meaning |
| :--- | :--- |
| `--json` | Print JSON instead of text. |

### `trm hook`

Report an agent lifecycle hook event to the daemon (always exits 0).

```text
trm hook [OPTIONS] <EVENT>
```

| Argument | Meaning |
| :--- | :--- |
| `EVENT` | What happened, such as `Stop` or `agy:working`. |
| `--stdin` | Read the hook's JSON payload from stdin and report its permission mode. |

### `trm statusline`

Report agent status-line telemetry to the daemon and optionally wrap an existing command.

```text
trm statusline [OPTIONS]
```

| Argument | Meaning |
| :--- | :--- |
| `--agent AGENT` | Agent whose JSON comes on stdin. |
| `--wrap WRAP` | Command that prints the status line; it gets the same JSON. |

<!-- END GENERATED REFERENCE -->
