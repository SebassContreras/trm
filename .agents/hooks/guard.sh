#!/usr/bin/env bash
set -euo pipefail

payload="$(cat)"
[[ -z "${payload//[[:space:]]/}" ]] && exit 0

is_ag="0"
tool_name=""
file_path=""
command_str=""
parsed="0"

# Host detection that does not depend on a JSON parser (Antigravity sends camelCase toolCall).
payload_is_ag="0"
[[ "$payload" == *'"toolCall"'* ]] && payload_is_ag="1"

# Fail closed: Antigravity only honors exit 0 + JSON deny; Claude Code blocks on exit 2.
fail_closed() {
  if [[ "$payload_is_ag" == "1" ]]; then
    printf '{"decision":"deny","reason":"Guardrail could not inspect the tool payload: %s"}\n' "$1"
    exit 0
  fi
  printf 'Blocked by guardrail: %s\n' "$1" >&2
  exit 2
}

if command -v jq >/dev/null 2>&1; then
  {
    IFS= read -r -d '' parsed || true
    IFS= read -r -d '' is_ag || true
    IFS= read -r -d '' tool_name || true
    IFS= read -r -d '' file_path || true
    IFS= read -r -d '' command_str || true
  } < <(
    # Build all fields first so a mid-expression error emits nothing (=> fail closed).
    printf '%s' "$payload" | jq -j '
      [
        "1",
        (if .toolCall then "1" else "0" end),
        (.toolCall.name // .tool_name // ""),
        ((.toolCall.args // .tool_input // {}) as $a
          | ($a.Path // $a.path // $a.filePath // $a.file_path // $a.AbsolutePath // $a.TargetFile // $a.notebook_path // "")),
        ((.toolCall.args // .tool_input // {}) as $a
          | ($a.CommandLine // $a.commandLine // $a.command // ""))
      ] | map(tostring) | join("\u0000") + "\u0000"
    ' 2>/dev/null || true
  )
elif command -v python3 >/dev/null 2>&1; then
  {
    IFS= read -r -d '' parsed || true
    IFS= read -r -d '' is_ag || true
    IFS= read -r -d '' tool_name || true
    IFS= read -r -d '' file_path || true
    IFS= read -r -d '' command_str || true
  } < <(
    printf '%s' "$payload" | python3 -I -c '
import json, sys
try:
    p = json.load(sys.stdin)
except Exception:
    sys.exit(0)
ag = "1" if p.get("toolCall") else "0"
tc = p.get("toolCall") or {}
args = tc.get("args") or p.get("tool_input") or {}
tool = tc.get("name") or p.get("tool_name") or ""
def first(*keys):
    for k in keys:
        v = args.get(k)
        if v:
            return v
    return ""
path = first("Path", "path", "filePath", "file_path", "AbsolutePath", "TargetFile", "notebook_path")
cmd = first("CommandLine", "commandLine", "command")
sys.stdout.write(f"1\0{ag}\0{tool}\0{path}\0{cmd}\0")
' 2>/dev/null || true
  )
else
  fail_closed "jq or python3 is required"
fi

# Non-empty payload that could not be parsed: deny instead of allowing everything.
[[ "$parsed" == "1" ]] || fail_closed "invalid JSON"

deny() {
  local reason="$1"
  if [[ "$is_ag" == "1" ]]; then
    if command -v jq >/dev/null 2>&1; then
      jq -nc --arg r "$reason" '{decision: "deny", reason: $r}'
    elif command -v python3 >/dev/null 2>&1; then
      python3 -I -c 'import json, sys; print(json.dumps({"decision": "deny", "reason": sys.argv[1]}))' "$reason"
    else
      printf '{"decision":"deny","reason":"Blocked by guardrail."}\n'
    fi
    exit 0
  fi
  printf 'Blocked by guardrail: %s\n' "$reason" >&2
  exit 2
}

is_secret_path() {
  local target="$1"
  # Allow .env.example explicitly
  if [[ "$target" =~ (^|/)\.env\.example$ ]]; then
    return 1
  fi
  [[ "$target" =~ (^|/)\.env(\.[^/[:space:]]+)?$ ]] && return 0
  [[ "$target" =~ (^|/)secrets(/|$) ]] && return 0
  [[ "$target" =~ \.(pem|key)$ ]] && return 0
  [[ "$target" =~ (^|/|~)\.ssh(/|$) ]] && return 0
  return 1
}

# User-global agent config paths (do NOT match repo-local .claude/ or .agents/).
is_global_agent_config_path() {
  local target="$1"
  local home_prefix='^(~|\$HOME|\$\{HOME\}|/home/[^/]+|/root|/Users/[^/]+)'
  [[ "$target" =~ ${home_prefix}/(\.claude(/|$)|\.gemini/(antigravity-cli|config)(/|$)|\.codex(/|$)|\.config/(claude|opencode)(/|$)) ]] && return 0
  return 1
}

# 1. Protect secret files in file tools
if [[ -n "$file_path" ]] && is_secret_path "$file_path"; then
  deny "Access to secret path \"$file_path\" is blocked."
fi

# 1b. Block writes/edits to user-global agent configuration files so trm stays agent-agnostic.
if [[ -n "$file_path" ]] &&
   [[ "$tool_name" == "write_file" || "$tool_name" == "edit_file" || "$tool_name" == "Write" || "$tool_name" == "Edit" || "$tool_name" == "NotebookEdit" ]] &&
   is_global_agent_config_path "$file_path"; then
  deny "Modifying user-global agent config \"$file_path\" is forbidden; trm must stay agent-config-agnostic."
fi

# 2. Inspect shell commands
if [[ "$tool_name" == "run_command" || "$tool_name" == "Bash" ]]; then
  # Drop only whole .env.example tokens so `.env.example.local` stays visible as a secret.
  scan_cmd="$(printf '%s' "$command_str" | sed -E 's/\.env\.example([^A-Za-z0-9._-]|$)/\1/g')"
  # tr instead of ${var,,}: macOS ships bash 3.2, where a bad substitution would fail open.
  cmd_lc="$(printf '%s' "$command_str" | tr '[:upper:]' '[:lower:]')"

  # `git` plus optional global options (-C <dir>, -c <k=v>, --git-dir <d>, --no-pager, ...).
  git_re='git([[:space:]]+(-C|-c|--git-dir|--work-tree|--namespace)[[:space:]]+[^[:space:]]+|[[:space:]]+--?[a-zA-Z][a-zA-Z-]*(=[^[:space:]]+)?)*[[:space:]]+'

  # --no-verify anywhere in a hook-running git subcommand; -n (incl. combined short flags
  # like -an) only for commit, since `git push -n` is a dry-run and `git merge -n` is --no-stat.
  if [[ "$command_str" =~ ${git_re}(commit|push|merge|am|rebase|cherry-pick)[^\;\&\|]*[[:space:]]--no-verify([[:space:]]|$) ]] ||
     [[ "$command_str" =~ ${git_re}commit[^\;\&\|]*[[:space:]]-[a-zA-Z]*n[a-zA-Z]*([[:space:]]|$) ]] ||
     [[ "$command_str" =~ git[^\;\&\|]*[[:space:]]-c[[:space:]]*core\.hooksPath= ]]; then
    deny "Bypassing git hooks (--no-verify / -n / core.hooksPath override) is forbidden."
  fi

  if [[ "$command_str" =~ ${git_re}push.*(--force|-f|--force-with-lease)([[:space:]=]|$).*(^|[[:space:]:])(main|master)([[:space:]]|$) ]] ||
     [[ "$command_str" =~ ${git_re}push.*(^|[[:space:]:])(main|master)([[:space:]]|$).*(--force|-f|--force-with-lease)([[:space:]=]|$) ]] ||
     [[ "$command_str" =~ ${git_re}push[[:space:]].*[[:space:]]\+(refs/heads/)?(main|master)([[:space:]]|$) ]]; then
    deny "Force-pushing to main/master is forbidden."
  fi

  if [[ "$scan_cmd" =~ ${git_re}add[[:space:]].*\.env(\.[^[:space:]]+)?([[:space:]\"\']|$) ]]; then
    deny "Staging .env files is forbidden."
  fi

  if [[ "$command_str" =~ ${git_re}commit ]] &&
     printf '%s' "$command_str" | grep -qiE '(Co-authored-by:[[:space:]]*(Claude|Gemini|Copilot|Cursor|AI)([^A-Za-z]|$)|Generated[[:space:]]+with[[:space:]]+(Claude|Gemini|AI)([^A-Za-z]|$))'; then
    deny "AI attribution trailers in commits are forbidden."
  fi

  # Secret reads: a known reader/interpreter verb, or input redirection, plus a secret path token.
  if { [[ "$scan_cmd" =~ (^|[[:space:]\;\&\|\(])(cat|head|tail|less|more|bat|nl|tac|cut|sort|uniq|diff|cmp|jq|yq|vi|vim|nvim|nano|emacs|cp|mv|scp|rsync|tar|zip|base64|xxd|od|hexdump|strings|grep|rg|sed|awk|source|\.|python|python3|node|ruby|perl|php|xargs|curl)[[:space:]] ]] ||
       [[ "$scan_cmd" == *"<"* ]]; } &&
     [[ "$scan_cmd" =~ (^|[[:space:]/\"\'=\<\(])(\.env(\.[^[:space:]\"\'\)]+)?|secrets/|[^[:space:]]+\.(pem|key)([^[:alnum:]_]|$)|~?/?\.ssh/) ]]; then
    deny "Reading or copying secret files via shell is forbidden."
  fi

  if [[ "$command_str" =~ rm[[:space:]]+((-[a-zA-Z]+|--recursive|--force|--)[[:space:]]+)+(/|/\*|\.|\./|\*|\./\*|~|~/|~/\*|\$HOME|\$HOME/|\"\$HOME\"|\$\{HOME\})([[:space:]\;\&\|]|$) ]] ||
     [[ "$cmd_lc" =~ (^|[[:space:]\;\"\'\(])(drop[[:space:]]+(database|table)|truncate[[:space:]]+table)[[:space:]] ]]; then
    deny "Destructive command requires explicit user execution."
  fi

  # Block shell commands that write/modify user-global agent config files.
  agent_cfg_re='(~|\$HOME|\$\{HOME\}|/home/[^/[:space:]"'\'']+|/root|/Users/[^/[:space:]"'\'']+)/(\.claude(/|$|[[:space:]"'\''])|\.gemini/(antigravity-cli|config)(/|$|[[:space:]"'\''])|\.codex(/|$|[[:space:]"'\''])|\.config/(claude|opencode)(/|$|[[:space:]"'\'']))'
  agent_redir_re='>>?'
  if [[ "$command_str" =~ ${agent_cfg_re} ]] &&
     { [[ "$command_str" =~ ${agent_redir_re} ]] ||
       [[ "$command_str" =~ (^|[[:space:]\;\&\|\(])(tee|cp|mv|rm|rmdir|touch|truncate|install|chmod|chown|ln)[[:space:]] ]] ||
       [[ "$command_str" =~ (^|[[:space:]\;\&\|\(])(sed|perl)[[:space:]]+(-[a-zA-Z]*i|--in-place) ]]; }; then
    deny "Modifying user-global agent config via shell is forbidden; trm must stay agent-config-agnostic."
  fi
fi

exit 0
