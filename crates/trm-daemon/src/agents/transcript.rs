//! Defensive read-only transcript parsers for Claude Code and Antigravity CLI (`agy`).
//!
//! Transcript formats are internal to each agent CLI and may evolve at any time: unknown fields,
//! unknown record types, and malformed/partial JSONL lines are silently omitted rather than
//! failing the RPC. Disk reads are strictly bounded (`MAX_TRANSCRIPT_BYTES`), never follow
//! symlinks or block on FIFOs (`O_NOFOLLOW | O_NONBLOCK` + fd `is_file()`), and are confined
//! to validated session IDs under canonical agent directories inside `$HOME`.

use std::{
    collections::{HashMap, VecDeque},
    fs::File,
    io::{Read as _, Seek as _, SeekFrom},
    path::{Component, Path, PathBuf},
};

use rustix::fs::{Mode, OFlags};
use serde_json::Value;
use trm_proto::{AgentKind, ChatEntry, ChatRole, MAX_TRANSCRIPT_ITEMS, is_valid_agent_session_id};

use super::{claude, truncate_chars};

/// Maximum tail bytes read from a single transcript file on disk (1 MiB).
const MAX_TRANSCRIPT_BYTES: u64 = 1024 * 1024;

/// Maximum aggregate wire byte budget for returned `ChatEntry` items (well below `MAX_FRAME_LEN`).
const MAX_TRANSCRIPT_WIRE_BYTES: usize = 2 * 1024 * 1024;

/// Maximum character length kept per single chat message text.
const MAX_ENTRY_TEXT_CHARS: usize = 32 * 1024;

/// Maximum character length kept for a folded tool detail preview.
const MAX_TOOL_DETAIL_CHARS: usize = 2048;

/// Maximum character length kept for a one-line tool summary.
const MAX_TOOL_SUMMARY_CHARS: usize = 120;

/// Maximum character length kept for a tool name badge.
const MAX_TOOL_NAME_CHARS: usize = 128;

/// Maximum character length kept for an entry timestamp string.
const MAX_TIMESTAMP_CHARS: usize = 64;

/// Result of reading and parsing an agent's transcript from disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTranscript {
    pub entries: Vec<ChatEntry>,
    pub truncated: bool,
}

/// Locates and defensively parses the JSONL transcript of `agent` for `session_id` under `home`.
///
/// Returns `None` when the agent has no supported transcript format, `session_id` is invalid, or
/// the transcript file does not exist or fails confinement checks.
pub fn read_agent_transcript(
    home: &Path,
    agent: AgentKind,
    session_id: Option<&str>,
    pid: Option<i32>,
    cwd: &Path,
    max_items: u32,
) -> Option<ParsedTranscript> {
    let limit = usize::try_from(max_items.clamp(1, MAX_TRANSCRIPT_ITEMS)).unwrap_or(200);
    let (base_dir, path) = resolve_transcript_path(home, agent, session_id, pid, cwd)?;
    let (raw, file_truncated) = read_jsonl_tail(&base_dir, &path)?;
    let (entries, list_truncated) = match agent {
        AgentKind::Claude => parse_claude_jsonl(&raw, limit),
        AgentKind::Agy => parse_agy_jsonl(&raw, limit),
        AgentKind::Opencode => return None,
    };
    Some(ParsedTranscript {
        entries,
        truncated: file_truncated || list_truncated,
    })
}

/// Opens `path` read-only strictly inside `base_dir` without following symlinks or blocking on
/// FIFOs/devices.
pub(crate) fn open_confined_regular_file(base_dir: &Path, path: &Path) -> Option<File> {
    let canon_base = std::fs::canonicalize(base_dir).ok()?;
    let parent = path.parent()?;
    let file_name = path.file_name()?;
    let mut components = Path::new(file_name).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => {}
        _ => return None,
    }
    let canon_parent = std::fs::canonicalize(parent).ok()?;
    if !canon_parent.starts_with(&canon_base) {
        return None;
    }
    let target = canon_parent.join(file_name);
    let fd = rustix::fs::open(
        &target,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .ok()?;
    let file = File::from(fd);
    let meta = file.metadata().ok()?;
    meta.is_file().then_some(file)
}

fn resolve_transcript_path(
    home: &Path,
    agent: AgentKind,
    session_id: Option<&str>,
    pid: Option<i32>,
    cwd: &Path,
) -> Option<(PathBuf, PathBuf)> {
    match agent {
        AgentKind::Claude => {
            let base = home.join(".claude/projects");
            if let Some(id) = session_id.filter(|id| is_valid_agent_session_id(id)) {
                let direct = claude::transcript_path(home, &cwd.to_string_lossy(), id);
                if open_confined_regular_file(&base, &direct).is_some() {
                    return Some((base, direct));
                }
            }
            if let Some(pid) = pid
                && let Some(live) = claude::live_transcript_path(home, pid)
                && open_confined_regular_file(&base, &live).is_some()
            {
                return Some((base, live));
            }
            None
        }
        AgentKind::Agy => {
            let id = session_id.filter(|id| is_valid_agent_session_id(id))?;
            let base = home.join(".gemini/antigravity-cli/brain");
            let path = base
                .join(id)
                .join(".system_generated/logs/transcript.jsonl");
            open_confined_regular_file(&base, &path).map(|_| (base, path))
        }
        AgentKind::Opencode => None,
    }
}

fn read_jsonl_tail(base_dir: &Path, path: &Path) -> Option<(String, bool)> {
    let mut file = open_confined_regular_file(base_dir, path)?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(MAX_TRANSCRIPT_BYTES);
    let truncated = start > 0;
    if start > 0 {
        file.seek(SeekFrom::Start(start)).ok()?;
    }
    let cap = usize::try_from((len - start).min(MAX_TRANSCRIPT_BYTES)).unwrap_or(0);
    let mut buf = Vec::with_capacity(cap);
    file.take(MAX_TRANSCRIPT_BYTES).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    // When seeking mid-file, discard the partial first line so JSON parsing starts cleanly.
    let aligned = if truncated {
        text.split_once('\n').map_or("", |(_, rest)| rest)
    } else {
        text.as_ref()
    };
    Some((aligned.to_owned(), truncated))
}

/// Bounded sliding window of `ChatEntry` items that enforces both item count and aggregate wire
/// byte budget while preserving monotonic indices.
struct EntryWindow {
    entries: VecDeque<ChatEntry>,
    next_index: u64,
    wire_bytes: usize,
    max_items: usize,
    max_wire_bytes: usize,
    truncated: bool,
}

impl EntryWindow {
    fn new(max_items: usize, max_wire_bytes: usize) -> Self {
        Self {
            entries: VecDeque::with_capacity(max_items.min(256)),
            next_index: 0,
            wire_bytes: 0,
            max_items: max_items.max(1),
            max_wire_bytes,
            truncated: false,
        }
    }

    fn entry_wire_cost(entry: &ChatEntry) -> usize {
        entry.text.len()
            + entry.tool_name.as_ref().map_or(0, String::len)
            + entry.tool_detail.as_ref().map_or(0, String::len)
            + entry.timestamp.as_ref().map_or(0, String::len)
            + 64
    }

    fn push(
        &mut self,
        role: ChatRole,
        text: String,
        tool_name: Option<String>,
        tool_detail: Option<String>,
        is_error: bool,
        timestamp: Option<String>,
    ) -> u64 {
        let index = self.next_index;
        self.next_index += 1;
        let entry = ChatEntry {
            index,
            role,
            text: truncate_chars(&text, MAX_ENTRY_TEXT_CHARS),
            tool_name: tool_name.map(|n| truncate_chars(&n, MAX_TOOL_NAME_CHARS)),
            tool_detail: tool_detail.map(|d| truncate_chars(&d, MAX_TOOL_DETAIL_CHARS)),
            is_error,
            timestamp: timestamp.map(|t| truncate_chars(&t, MAX_TIMESTAMP_CHARS)),
        };
        let cost = Self::entry_wire_cost(&entry);
        self.wire_bytes += cost;
        self.entries.push_back(entry);

        while self.entries.len() > self.max_items
            || (self.wire_bytes > self.max_wire_bytes && self.entries.len() > 1)
        {
            if let Some(evicted) = self.entries.pop_front() {
                self.wire_bytes = self.wire_bytes.saturating_sub(Self::entry_wire_cost(&evicted));
                self.truncated = true;
            }
        }
        index
    }

    fn mark_error_by_index(&mut self, index: u64) {
        if let Some(entry) = self.entries.iter_mut().rev().find(|e| e.index == index) {
            entry.is_error = true;
        }
    }

    fn mark_last_tool_error(&mut self) {
        if let Some(last_tool) = self
            .entries
            .iter_mut()
            .rev()
            .find(|e| e.role == ChatRole::Tool)
        {
            last_tool.is_error = true;
        }
    }

    fn finish(self) -> (Vec<ChatEntry>, bool) {
        (self.entries.into_iter().collect(), self.truncated)
    }
}

/// Defensively parses Claude Code's session JSONL into structured chat entries.
pub fn parse_claude_jsonl(raw: &str, max_items: usize) -> (Vec<ChatEntry>, bool) {
    parse_claude_jsonl_with_budget(raw, max_items, MAX_TRANSCRIPT_WIRE_BYTES)
}

fn parse_claude_jsonl_with_budget(
    raw: &str,
    max_items: usize,
    max_wire_bytes: usize,
) -> (Vec<ChatEntry>, bool) {
    let mut window = EntryWindow::new(max_items, max_wire_bytes);
    let mut tool_indices: HashMap<String, u64> = HashMap::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if val.get("isMeta").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let timestamp = val
            .get("timestamp")
            .and_then(Value::as_str)
            .map(|t| truncate_chars(t, MAX_TIMESTAMP_CHARS));
        let Some(kind) = val.get("type").and_then(Value::as_str) else {
            continue;
        };
        let Some(content) = val.get("message").and_then(|m| m.get("content")) else {
            continue;
        };

        match kind {
            "user" => {
                if let Some(text) = content.as_str() {
                    let clean = strip_claude_command_tags(text);
                    if !clean.is_empty() {
                        window.push(ChatRole::User, clean, None, None, false, timestamp);
                    }
                } else if let Some(blocks) = content.as_array() {
                    let mut user_parts = Vec::new();
                    for block in blocks {
                        match block.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                if let Some(t) = block.get("text").and_then(Value::as_str) {
                                    let clean = strip_claude_command_tags(t);
                                    if !clean.is_empty() {
                                        user_parts.push(clean);
                                    }
                                }
                            }
                            Some("tool_result") => {
                                if let Some(tool_id) =
                                    block.get("tool_use_id").and_then(Value::as_str)
                                    && let Some(&idx) = tool_indices.get(tool_id)
                                    && block.get("is_error").and_then(Value::as_bool) == Some(true)
                                {
                                    window.mark_error_by_index(idx);
                                }
                            }
                            _ => {}
                        }
                    }
                    if !user_parts.is_empty() {
                        window.push(
                            ChatRole::User,
                            user_parts.join("\n\n"),
                            None,
                            None,
                            false,
                            timestamp,
                        );
                    }
                }
            }
            "assistant" => {
                if let Some(blocks) = content.as_array() {
                    for block in blocks {
                        match block.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                if let Some(t) = block
                                    .get("text")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                {
                                    window.push(
                                        ChatRole::Assistant,
                                        t.to_owned(),
                                        None,
                                        None,
                                        false,
                                        timestamp.clone(),
                                    );
                                }
                            }
                            Some("tool_use") => {
                                let name = block
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("tool");
                                let name_short = truncate_chars(name, MAX_TOOL_NAME_CHARS);
                                let input = block.get("input");
                                let summary = summarize_tool_call(&name_short, input);
                                let detail = input.and_then(format_tool_detail);
                                let idx = window.push(
                                    ChatRole::Tool,
                                    summary,
                                    Some(name_short),
                                    detail,
                                    false,
                                    timestamp.clone(),
                                );
                                if let Some(id) = block.get("id").and_then(Value::as_str) {
                                    tool_indices.insert(id.to_owned(), idx);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }

    window.finish()
}

/// Defensively parses Antigravity CLI (`agy`) `transcript.jsonl` into structured chat entries.
pub fn parse_agy_jsonl(raw: &str, max_items: usize) -> (Vec<ChatEntry>, bool) {
    let mut window = EntryWindow::new(max_items, MAX_TRANSCRIPT_WIRE_BYTES);

    for line in raw.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let source = val.get("source").and_then(Value::as_str).unwrap_or("");
        let kind = val.get("type").and_then(Value::as_str).unwrap_or("");
        let timestamp = val
            .get("created_at")
            .and_then(Value::as_str)
            .map(|t| truncate_chars(t, MAX_TIMESTAMP_CHARS));

        match (source, kind) {
            ("USER_EXPLICIT", "USER_INPUT") => {
                if let Some(raw_text) = val.get("content").and_then(Value::as_str) {
                    let clean = strip_user_request_tags(raw_text);
                    if !clean.is_empty() {
                        window.push(ChatRole::User, clean, None, None, false, timestamp);
                    }
                }
            }
            ("MODEL", "PLANNER_RESPONSE") => {
                if let Some(text) = val
                    .get("content")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    window.push(
                        ChatRole::Assistant,
                        text.to_owned(),
                        None,
                        None,
                        false,
                        timestamp.clone(),
                    );
                }
                if let Some(calls) = val.get("tool_calls").and_then(Value::as_array) {
                    for call in calls {
                        let name = call.get("name").and_then(Value::as_str).unwrap_or("tool");
                        let name_short = truncate_chars(name, MAX_TOOL_NAME_CHARS);
                        let args = call.get("args");
                        let summary = summarize_tool_call(&name_short, args);
                        let detail = args.and_then(format_tool_detail);
                        window.push(
                            ChatRole::Tool,
                            summary,
                            Some(name_short),
                            detail,
                            false,
                            timestamp.clone(),
                        );
                    }
                }
            }
            ("MODEL", "GENERIC") => {
                let failed = val
                    .get("exit_code")
                    .and_then(Value::as_i64)
                    .is_some_and(|code| code != 0);
                if failed {
                    window.mark_last_tool_error();
                }
            }
            _ => {}
        }
    }

    window.finish()
}

fn strip_user_request_tags(raw: &str) -> String {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix("<USER_REQUEST>")
        .and_then(|rest| rest.rsplit_once("</USER_REQUEST>").map(|(body, _)| body))
        .unwrap_or(trimmed);
    inner.trim().to_owned()
}

fn strip_claude_command_tags(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("<local-command-caveat>")
        || trimmed.starts_with("<local-command-stdout>")
        || trimmed.starts_with("<command-name>")
    {
        return String::new();
    }
    trimmed.to_owned()
}

/// Builds a concise 1-line summary for a folded tool call chip.
fn summarize_tool_call(name: &str, args: Option<&Value>) -> String {
    let Some(obj) = args.and_then(Value::as_object) else {
        return truncate_chars(name, MAX_TOOL_SUMMARY_CHARS);
    };
    let hint = [
        "toolSummary",
        "description",
        "command",
        "CommandLine",
        "file_path",
        "Path",
        "path",
        "pattern",
        "query",
    ]
    .into_iter()
    .find_map(|key| obj.get(key).and_then(Value::as_str))
    .map(|s| s.lines().next().unwrap_or("").trim())
    .filter(|s| !s.is_empty());

    match hint {
        Some(h) => truncate_chars(&format!("{name}: {h}"), MAX_TOOL_SUMMARY_CHARS),
        None => truncate_chars(name, MAX_TOOL_SUMMARY_CHARS),
    }
}

fn format_tool_detail(args: &Value) -> Option<String> {
    if args.is_null() {
        return None;
    }
    let text = serde_json::to_string_pretty(args).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty() && trimmed != "{}").then(|| truncate_chars(trimmed, MAX_TOOL_DETAIL_CHARS))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_jsonl_turns_folded_tools_errors_and_malformed_lines() {
        let jsonl = concat!(
            "not valid json at all\n",
            r#"{"type":"cost-state","totalCostUSD":0.12}"#, "\n",
            r#"{"type":"user","isMeta":true,"message":{"content":"hidden meta"}}"#, "\n",
            r#"{"type":"user","timestamp":"2026-12-31T10:00:00Z","message":{"content":"Fix the build"}}"#, "\n",
            r#"{"type":"assistant","timestamp":"2026-12-31T10:00:01Z","message":{"content":[{"type":"thinking","thinking":"secret"},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"cargo test"}}]}}"#, "\n",
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":true,"content":"failed"}]}}"#, "\n",
            r#"{"type":"assistant","timestamp":"2026-12-31T10:00:02Z","message":{"content":[{"type":"text","text":"Fixed **Cargo.toml**."}]}}"#, "\n",
            r#"{"type":"assistant","message":{"content":"unexpected-non-array"}}"#, "\n",
        );

        let (entries, truncated) = parse_claude_jsonl(jsonl, 50);
        assert!(!truncated);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].role, ChatRole::User);
        assert_eq!(entries[0].text, "Fix the build");
        assert_eq!(entries[1].role, ChatRole::Tool);
        assert_eq!(entries[1].tool_name.as_deref(), Some("Bash"));
        assert_eq!(entries[1].text, "Bash: cargo test");
        assert!(entries[1].is_error);
        assert_eq!(entries[2].role, ChatRole::Assistant);
        assert_eq!(entries[2].text, "Fixed **Cargo.toml**.");
    }

    #[test]
    fn parses_agy_jsonl_strips_user_request_tags_folds_tools_and_marks_failures() {
        let jsonl = concat!(
            "{broken json\n",
            r#"{"source":"SYSTEM","type":"SYSTEM_MESSAGE","content":"ignore me"}"#, "\n",
            r#"{"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-31T10:00:00Z","content":"<USER_REQUEST>\nCheck tests\n</USER_REQUEST>"}"#, "\n",
            r#"{"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-31T10:00:01Z","thinking":"hmm","tool_calls":[{"name":"run_command","args":{"CommandLine":"cargo test","toolSummary":"Run cargo test"}}]}"#, "\n",
            r#"{"source":"MODEL","type":"GENERIC","exit_code":101,"content":"error"}"#, "\n",
            r#"{"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-31T10:00:03Z","content":"One test failed."}"#, "\n",
        );

        let (entries, truncated) = parse_agy_jsonl(jsonl, 50);
        assert!(!truncated);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].role, ChatRole::User);
        assert_eq!(entries[0].text, "Check tests");
        assert_eq!(entries[1].role, ChatRole::Tool);
        assert_eq!(entries[1].tool_name.as_deref(), Some("run_command"));
        assert_eq!(entries[1].text, "run_command: Run cargo test");
        assert!(entries[1].is_error);
        assert_eq!(entries[2].role, ChatRole::Assistant);
        assert_eq!(entries[2].text, "One test failed.");
    }

    #[test]
    fn tail_cap_and_wire_budget_keep_newest_entries_with_stable_indices() {
        let mut raw = String::new();
        for i in 0..5 {
            raw.push_str(&format!(
                r#"{{"type":"user","message":{{"content":"msg-{i}"}}}}"#
            ));
            raw.push('\n');
        }
        let (entries, truncated) = parse_claude_jsonl(&raw, 2);
        assert!(truncated);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].index, 3);
        assert_eq!(entries[0].text, "msg-3");
        assert_eq!(entries[1].index, 4);
        assert_eq!(entries[1].text, "msg-4");

        // Oversized timestamp and wire budget cap prevent frame amplification.
        let huge_ts = "2".repeat(500);
        let huge_tool = "T".repeat(400);
        let big = format!(
            "{{\"type\":\"assistant\",\"timestamp\":\"{huge_ts}\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"1\",\"name\":\"{huge_tool}\",\"input\":{{\"k\":\"{}\"}}}}]}}}}\n\
             {{\"type\":\"user\",\"message\":{{\"content\":\"newest\"}}}}\n",
            "x".repeat(400)
        );
        let (entries, truncated) = parse_claude_jsonl_with_budget(&big, 50, 300);
        assert!(truncated);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].text, "newest");

        let (entries_full, _) = parse_claude_jsonl(&big, 50);
        assert!(
            entries_full[0]
                .timestamp
                .as_ref()
                .is_some_and(|t| t.chars().count() <= MAX_TIMESTAMP_CHARS + 1)
        );
        assert!(
            entries_full[0]
                .tool_name
                .as_ref()
                .is_some_and(|t| t.chars().count() <= MAX_TOOL_NAME_CHARS + 1)
        );
    }

    #[test]
    fn rejects_invalid_traversal_and_symlink_transcripts() -> Result<(), Box<dyn std::error::Error>>
    {
        let home = tempfile::tempdir()?;
        for bad in ["..", ".", "../../etc/passwd", "../escape"] {
            assert_eq!(
                read_agent_transcript(home.path(), AgentKind::Agy, Some(bad), None, home.path(), 50),
                None,
                "agy should reject {bad:?}"
            );
            assert_eq!(
                read_agent_transcript(
                    home.path(),
                    AgentKind::Claude,
                    Some(bad),
                    None,
                    home.path(),
                    50
                ),
                None,
                "claude should reject {bad:?}"
            );
        }

        // Symlink pointing to a file outside the brain directory must be rejected.
        let secret = home.path().join("outside-secret.jsonl");
        std::fs::write(
            &secret,
            r#"{"source":"USER_EXPLICIT","type":"USER_INPUT","content":"secret"}"#,
        )?;
        let agy_logs = home
            .path()
            .join(".gemini/antigravity-cli/brain/sym-test/.system_generated/logs");
        std::fs::create_dir_all(&agy_logs)?;
        std::os::unix::fs::symlink(&secret, agy_logs.join("transcript.jsonl"))?;
        assert_eq!(
            read_agent_transcript(
                home.path(),
                AgentKind::Agy,
                Some("sym-test"),
                None,
                home.path(),
                50
            ),
            None
        );
        Ok(())
    }
}
