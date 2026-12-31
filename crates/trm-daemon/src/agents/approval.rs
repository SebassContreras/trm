//! Claude Code interactive permission and `AskUserQuestion` dialog parser and PTY keystroke
//! responder.
//!
//! Designed around `MOB-S0` Q4 findings:
//! - Never blocks inside `PermissionRequest` hooks (which would freeze the PC terminal and are
//!   bypassed under `allowManagedHooksOnly`).
//! - Parses only recognized, structured Claude VT dialogs into `PendingApproval` with a
//!   deterministic `fingerprint`; unrecognized, active-working, idle-prompt, or oversized
//!   truncated screens return `None` (never blind approval).
//! - Only applies to `AgentKind::Claude`; `agy` and other agents are never parsed or approved.

use trm_proto::{
    AgentKind, ApprovalKind, ApprovalOption, PendingApproval, ProtocolError, SessionId,
};

use super::{is_horizontal_rule, screen::has_active_spinner};

const MAX_TITLE_CHARS: usize = 200;
const MAX_BODY_CHARS: usize = 2000;
const MAX_OPTION_LABEL_CHARS: usize = 200;
const MAX_OPTION_DESC_CHARS: usize = 300;
const MAX_CONTEXT_LINES: usize = 24;
const MAX_SCAN_LINES: usize = 48;
pub const MAX_APPROVAL_TEXT_BYTES: usize = 4096;

/// How one parsed choice is transmitted to the Claude TUI over the PTY.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChoiceKey {
    /// Numbered TUI option (`1`..=`9`).
    Digit(u8),
    /// Classic `(y/n)` or `[y/n]` confirmation key (`b'y'` or `b'n'`), sent with Enter.
    YesNo(u8),
}

/// Parsed live Claude dialog paired with the exact PTY keystroke mapping for every option.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedApproval {
    pub approval: PendingApproval,
    pub keys: Vec<ChoiceKey>,
}

/// Parses an active Claude Code permission or `AskUserQuestion` dialog from the headless VT
/// screen lines.
///
/// Returns `None` when no structured Claude dialog is active, when the agent is actively
/// working or sitting at its idle input box, or when the dialog exceeds exact display bounds
/// (never guesses or allows blind approval of truncated commands).
pub fn parse_claude_approval(session: SessionId, screen: &[String]) -> Option<ParsedApproval> {
    let tail_start = screen.len().saturating_sub(MAX_SCAN_LINES);
    let tail = &screen[tail_start..];
    if tail.iter().all(|l| l.trim().is_empty()) {
        return None;
    }
    if has_active_work_or_idle_input_box(tail) {
        return None;
    }

    if let Some(parsed) = parse_numbered_dialog(session, tail) {
        return Some(parsed);
    }
    parse_yes_no_dialog(session, tail)
}

/// Validates the requested option and builds the exact PTY byte sequence to answer `parsed`.
pub fn build_response_bytes(
    parsed: &ParsedApproval,
    option_index: u8,
    text: Option<&str>,
    bracketed_paste: bool,
) -> Result<Vec<u8>, ProtocolError> {
    let idx = usize::from(option_index);
    let option = parsed
        .approval
        .options
        .get(idx)
        .ok_or_else(|| ProtocolError::InvalidCommand {
            reason: format!("option index {option_index} is out of range"),
        })?;
    let key = *parsed
        .keys
        .get(idx)
        .ok_or_else(|| ProtocolError::InvalidCommand {
            reason: format!("option index {option_index} has no keystroke mapping"),
        })?;

    let cleaned_text = text.map(str::trim).filter(|s| !s.is_empty());
    if option.accepts_text {
        let Some(answer) = cleaned_text else {
            return Err(ProtocolError::InvalidCommand {
                reason: "this option requires a non-empty text answer".to_owned(),
            });
        };
        if answer.len() > MAX_APPROVAL_TEXT_BYTES {
            return Err(ProtocolError::InvalidCommand {
                reason: format!(
                    "answer text exceeds the {MAX_APPROVAL_TEXT_BYTES} byte limit"
                ),
            });
        }
        if answer
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\r' && c != '\t')
        {
            return Err(ProtocolError::InvalidCommand {
                reason: "answer text cannot contain control characters".to_owned(),
            });
        }
        let single_line = sanitize_inline_answer(answer);
        if single_line.is_empty() {
            return Err(ProtocolError::InvalidCommand {
                reason: "this option requires a non-empty text answer".to_owned(),
            });
        }
        let ChoiceKey::Digit(digit) = key else {
            return Err(ProtocolError::InvalidCommand {
                reason: "text answers are only supported for numbered question options".to_owned(),
            });
        };
        let mut out = Vec::with_capacity(single_line.len() + 16);
        out.push(digit);
        if bracketed_paste {
            out.extend_from_slice(b"\x1b[200~");
            out.extend_from_slice(single_line.as_bytes());
            out.extend_from_slice(b"\x1b[201~");
        } else {
            out.extend_from_slice(single_line.as_bytes());
        }
        out.push(b'\r');
        return Ok(out);
    }

    if cleaned_text.is_some() {
        return Err(ProtocolError::InvalidCommand {
            reason: "this option does not accept custom text".to_owned(),
        });
    }

    Ok(match key {
        ChoiceKey::Digit(d) => vec![d],
        ChoiceKey::YesNo(ch) => vec![ch, b'\r'],
    })
}

/// Collapses newlines and tabs into single spaces so write-in answers never trigger TUI Tab
/// focus navigation or premature Enter submission inside Claude's inline input box.
fn sanitize_inline_answer(answer: &str) -> String {
    let mut out = String::with_capacity(answer.len());
    for part in answer.split(['\r', '\n']) {
        let normalized = part.replace('\t', " ");
        let trimmed = normalized.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(trimmed);
    }
    out
}

/// Rejects screens that are actively streaming/spinning (`esc to interrupt`) or displaying
/// Claude's idle input box (`────\n❯ ...\n────`), preventing false positives from transcript text.
fn has_active_work_or_idle_input_box(lines: &[String]) -> bool {
    if has_active_spinner(lines) {
        return true;
    }
    let bottom_8: Vec<String> = lines
        .iter()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(8)
        .map(|l| l.to_ascii_lowercase())
        .collect();
    if bottom_8.iter().any(|l| l.contains("esc to interrupt")) {
        return true;
    }

    // Detect Claude's boxed input prompt (`────` ... `❯` ... `────`) near the bottom.
    if let Some(bottom_rule) = lines.iter().rposition(|l| is_horizontal_rule(l))
        && let Some(top_rule) = lines[..bottom_rule]
            .iter()
            .rposition(|l| is_horizontal_rule(l))
        && bottom_rule > top_rule + 1
        && bottom_rule - top_rule <= 8
    {
        let inside = &lines[top_rule + 1..bottom_rule];
        let has_prompt_glyph = inside.iter().any(|l| {
            let t = l.trim_start();
            t == "❯" || t.starts_with("❯ ")
        });
        let has_numbered_choice = inside
            .iter()
            .any(|l| parse_numbered_option_line(l).is_some());
        if has_prompt_glyph && !has_numbered_choice {
            return true;
        }
    }
    false
}

/// Collects non-empty dialog context lines above `before_idx` up to the nearest horizontal rule.
/// Returns `None` if more than `MAX_CONTEXT_LINES` non-empty lines precede the dialog without
/// hitting a rule or start-of-buffer, preventing silent truncation of oversized commands.
fn collect_context_lines(lines: &[String], before_idx: usize) -> Option<Vec<&str>> {
    let mut ctx_lines: Vec<&str> = Vec::new();
    let mut scan = before_idx;
    let mut non_empty_seen = 0usize;
    let mut hit_boundary = false;

    while scan > 0 {
        scan -= 1;
        let trimmed = lines[scan].trim();
        if is_horizontal_rule(trimmed) {
            hit_boundary = true;
            break;
        }
        if !trimmed.is_empty() {
            non_empty_seen += 1;
            if non_empty_seen > MAX_CONTEXT_LINES {
                return None;
            }
        }
        ctx_lines.push(lines[scan].trim_end());
    }
    let _ = hit_boundary;
    ctx_lines.reverse();
    while ctx_lines.first().is_some_and(|l| l.trim().is_empty()) {
        ctx_lines.remove(0);
    }
    while ctx_lines.last().is_some_and(|l| l.trim().is_empty()) {
        ctx_lines.pop();
    }
    Some(ctx_lines)
}

fn parse_numbered_dialog(session: SessionId, lines: &[String]) -> Option<ParsedApproval> {
    // Locate the trailing footer lines (navigation hints / blank lines) and skip past them.
    let mut end = lines.len();
    let mut saw_nav_footer = false;
    while end > 0 {
        let trimmed = lines[end - 1].trim();
        if trimmed.is_empty() || is_horizontal_rule(trimmed) {
            end -= 1;
            continue;
        }
        if is_dialog_footer_hint(trimmed) {
            saw_nav_footer = true;
            end -= 1;
            continue;
        }
        break;
    }
    if end == 0 {
        return None;
    }

    struct RawOpt {
        num: u8,
        line_idx: usize,
        has_cursor: bool,
        label: String,
        desc_lines: Vec<String>,
    }

    let mut parsed_opts: Vec<RawOpt> = Vec::new();
    let mut idx = end;
    let mut pending_desc: Vec<String> = Vec::new();

    while idx > 0 {
        idx -= 1;
        let line = &lines[idx];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if parsed_opts.last().is_some_and(|o| o.num == 1) {
                break;
            }
            continue;
        }
        if is_horizontal_rule(trimmed) {
            break;
        }
        if let Some((num, has_cursor, label)) = parse_numbered_option_line(line) {
            if let Some(prev) = parsed_opts.last()
                && num + 1 != prev.num
            {
                break;
            }
            pending_desc.reverse();
            parsed_opts.push(RawOpt {
                num,
                line_idx: idx,
                has_cursor,
                label: label.to_owned(),
                desc_lines: std::mem::take(&mut pending_desc),
            });
            if num == 1 {
                break;
            }
        } else if !parsed_opts.is_empty() {
            if line.starts_with("  ") || line.starts_with('\t') {
                pending_desc.push(trimmed.to_owned());
            } else {
                break;
            }
        } else if line.starts_with("  ") || line.starts_with('\t') {
            pending_desc.push(trimmed.to_owned());
        } else {
            return None;
        }
    }

    parsed_opts.reverse();
    if parsed_opts.len() < 2 || parsed_opts.first()?.num != 1 || parsed_opts.len() > 9 {
        return None;
    }

    // Strictly require an active TUI selection cursor (`❯` or `>`) so non-interactive markdown
    // lists in transcript prose never produce an actionable approval card.
    if !parsed_opts.iter().any(|o| o.has_cursor) {
        return None;
    }

    let first_opt_line = parsed_opts[0].line_idx;
    let ctx_lines = collect_context_lines(lines, first_opt_line)?;

    let ctx_lower: Vec<String> = ctx_lines
        .iter()
        .map(|l| l.trim().to_ascii_lowercase())
        .collect();
    let is_permission_prompt = ctx_lower.iter().any(|l| is_permission_question(l));

    let kind = if is_permission_prompt {
        ApprovalKind::Permission
    } else if saw_nav_footer {
        ApprovalKind::Question
    } else {
        return None;
    };

    let (title, body) = split_exact_title_and_body(&ctx_lines, kind)?;

    let mut options = Vec::with_capacity(parsed_opts.len());
    let mut keys = Vec::with_capacity(parsed_opts.len());
    for (pos, raw) in parsed_opts.into_iter().enumerate() {
        let index = u8::try_from(pos).ok()?;
        let label = raw.label.trim().to_owned();
        if label.chars().count() > MAX_OPTION_LABEL_CHARS {
            return None;
        }
        let description = if raw.desc_lines.is_empty() {
            None
        } else {
            let joined = raw.desc_lines.join(" ");
            if joined.chars().count() > MAX_OPTION_DESC_CHARS {
                return None;
            }
            Some(joined)
        };
        let accepts_text = kind == ApprovalKind::Question && is_write_in_option(&label);
        options.push(ApprovalOption {
            index,
            label,
            description,
            accepts_text,
        });
        keys.push(ChoiceKey::Digit(b'0' + raw.num));
    }

    let fingerprint = compute_fingerprint(kind, &title, body.as_deref(), &options);
    Some(ParsedApproval {
        approval: PendingApproval {
            session,
            agent: AgentKind::Claude,
            kind,
            fingerprint,
            title,
            body,
            options,
        },
        keys,
    })
}

fn parse_yes_no_dialog(session: SessionId, lines: &[String]) -> Option<ParsedApproval> {
    // Only consider the bottom-most non-empty, non-rule line so prose or code above cannot match.
    let (prompt_idx, prompt_line) = lines
        .iter()
        .enumerate()
        .rev()
        .find(|(_, l)| {
            let t = l.trim();
            !t.is_empty() && !is_horizontal_rule(t)
        })
        .map(|(i, l)| (i, l.as_str()))?;

    // Reject indented prose, code, bullets, quotes, or box-drawing lines.
    if prompt_line.starts_with("  ") || prompt_line.starts_with('\t') {
        return None;
    }
    let trimmed = prompt_line.trim();
    if trimmed.starts_with([
        '>', '❯', '"', '\'', '`', '-', '*', '•', '●', '◯', '⏺', '│', '┃', '─',
    ]) {
        return None;
    }
    let low = trimmed.to_ascii_lowercase();
    let has_yn_suffix = low.ends_with("(y/n)")
        || low.ends_with("[y/n]")
        || low.ends_with("(y/n)?")
        || low.ends_with("[y/n]?");
    if !has_yn_suffix || !is_permission_question(&low) {
        return None;
    }

    let ctx_lines = collect_context_lines(lines, prompt_idx)?;
    if trimmed.chars().count() > MAX_TITLE_CHARS {
        return None;
    }
    let title = trimmed.to_owned();
    let body = if ctx_lines.is_empty() {
        None
    } else {
        let joined = ctx_lines.join("\n");
        if joined.chars().count() > MAX_BODY_CHARS {
            return None;
        }
        Some(joined)
    };
    let options = vec![
        ApprovalOption {
            index: 0,
            label: "Yes".to_owned(),
            description: None,
            accepts_text: false,
        },
        ApprovalOption {
            index: 1,
            label: "No".to_owned(),
            description: None,
            accepts_text: false,
        },
    ];
    let fingerprint = compute_fingerprint(
        ApprovalKind::Permission,
        &title,
        body.as_deref(),
        &options,
    );
    Some(ParsedApproval {
        approval: PendingApproval {
            session,
            agent: AgentKind::Claude,
            kind: ApprovalKind::Permission,
            fingerprint,
            title,
            body,
            options,
        },
        keys: vec![ChoiceKey::YesNo(b'y'), ChoiceKey::YesNo(b'n')],
    })
}

/// Splits `ctx_lines` into `(title, body)` without silent truncation; returns `None` if either
/// exceeds display caps so oversized commands fall back safely to desktop approval.
fn split_exact_title_and_body(
    ctx_lines: &[&str],
    kind: ApprovalKind,
) -> Option<(String, Option<String>)> {
    let default_title = match kind {
        ApprovalKind::Permission => "Permission requested",
        ApprovalKind::Question => "Question from Claude",
    };
    let Some(last_idx) = ctx_lines.iter().rposition(|l| !l.trim().is_empty()) else {
        return Some((default_title.to_owned(), None));
    };
    let title = ctx_lines[last_idx].trim();
    if title.chars().count() > MAX_TITLE_CHARS {
        return None;
    }
    let mut head: Vec<&str> = ctx_lines[..last_idx].to_vec();
    while head.last().is_some_and(|l| l.trim().is_empty()) {
        head.pop();
    }
    let body = if head.is_empty() {
        None
    } else {
        let joined = head.join("\n");
        if joined.chars().count() > MAX_BODY_CHARS {
            return None;
        }
        Some(joined)
    };
    Some((title.to_owned(), body))
}

fn parse_numbered_option_line(line: &str) -> Option<(u8, bool, &str)> {
    let trimmed = line.trim_start();
    let (has_cursor, rest) = if let Some(after) = trimmed.strip_prefix("❯ ") {
        (true, after.trim_start())
    } else if let Some(after) = trimmed.strip_prefix("> ") {
        (true, after.trim_start())
    } else {
        (false, trimmed)
    };
    let bytes = rest.as_bytes();
    if bytes.len() < 4 || !(b'1'..=b'9').contains(&bytes[0]) || bytes[1] != b'.' || bytes[2] != b' '
    {
        return None;
    }
    let label = rest[3..].trim();
    (!label.is_empty()).then_some((bytes[0] - b'0', has_cursor, label))
}

fn is_permission_question(lower: &str) -> bool {
    lower.contains("do you want to")
        || lower.contains("allow this")
        || lower.contains("would you like to")
        || lower.contains("requesting permission")
        || lower.contains("run this command?")
}

fn is_dialog_footer_hint(trimmed: &str) -> bool {
    let l = trimmed.to_ascii_lowercase();
    l.contains("enter to select")
        || l.contains("enter select")
        || l.contains("enter to confirm")
        || l.contains("enter to submit")
        || l.contains("↑/↓ to navigate")
        || l.contains("↑/↓ navigate")
        || l.contains("up/down to navigate")
        || l.contains("arrow keys to navigate")
        || l.contains("tab/arrow keys")
        || l.contains("submit answers")
        || (l.contains("esc to cancel") && !l.contains("continuing automatically"))
        || (l.contains("esc skip") && l.contains("navigate"))
}

fn is_write_in_option(label: &str) -> bool {
    let l = label.trim().to_ascii_lowercase();
    matches!(
        l.as_str(),
        "type something" | "type something." | "type something…" | "other" | "other:" | "other."
    ) || l.starts_with("other (type")
        || l.contains("write-in")
}

/// Deterministic 64-bit FNV-1a hex fingerprint of the full untruncated dialog content and choices.
fn compute_fingerprint(
    kind: ApprovalKind,
    title: &str,
    body: Option<&str>,
    options: &[ApprovalOption],
) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x100000001b3);
    };
    mix(match kind {
        ApprovalKind::Permission => b"permission",
        ApprovalKind::Question => b"question",
    });
    mix(title.as_bytes());
    if let Some(b) = body {
        mix(b.as_bytes());
    }
    for opt in options {
        mix(&[opt.index, u8::from(opt.accepts_text)]);
        mix(opt.label.as_bytes());
        if let Some(d) = opt.description.as_deref() {
            mix(d.as_bytes());
        }
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn parses_claude_bash_permission_dialog_with_context_and_choices() -> Result<(), String> {
        let screen = lines(concat!(
            "● I will run the test suite now.\n",
            "──────── session-1 ─────────────────────\n",
            " Bash command\n",
            "\n",
            "   cargo test --workspace\n",
            "   Run workspace tests\n",
            "\n",
            " Do you want to proceed?\n",
            " ❯ 1. Yes\n",
            "   2. Yes, and don't ask again for cargo test commands in /repo\n",
            "   3. No, and tell Claude what to do differently (esc)\n",
        ));

        let parsed = parse_claude_approval(SessionId(7), &screen)
            .ok_or("should parse Claude permission dialog")?;
        assert_eq!(parsed.approval.kind, ApprovalKind::Permission);
        assert_eq!(parsed.approval.agent, AgentKind::Claude);
        assert_eq!(parsed.approval.title, "Do you want to proceed?");
        let body = parsed.approval.body.as_deref().ok_or("expected body")?;
        assert!(body.contains("Bash command"), "{body}");
        assert!(body.contains("cargo test --workspace"), "{body}");
        assert!(!body.contains("I will run the test suite now"), "{body}");
        assert_eq!(parsed.approval.options.len(), 3);
        assert_eq!(parsed.approval.options[0].label, "Yes");
        assert!(!parsed.approval.options[2].accepts_text);
        assert_eq!(
            parsed.keys,
            vec![
                ChoiceKey::Digit(b'1'),
                ChoiceKey::Digit(b'2'),
                ChoiceKey::Digit(b'3'),
            ]
        );

        let parsed_again = parse_claude_approval(SessionId(7), &screen).ok_or("same dialog")?;
        assert_eq!(parsed.approval.fingerprint, parsed_again.approval.fingerprint);

        let other = lines(concat!(
            "────────────────────────────────────────\n",
            " Bash command\n",
            "   rm -rf /tmp/foo\n",
            " Do you want to proceed?\n",
            " ❯ 1. Yes\n",
            "   2. No\n",
        ));
        let parsed_other = parse_claude_approval(SessionId(7), &other).ok_or("other dialog")?;
        assert_ne!(parsed.approval.fingerprint, parsed_other.approval.fingerprint);
        Ok(())
    }

    #[test]
    fn parses_claude_ask_user_question_with_descriptions_write_in_and_normal_other()
    -> Result<(), String> {
        let screen = lines(concat!(
            "────────────────────────────────────────\n",
            "  ☐ Auth method\n",
            "\n",
            "  Which authentication method should we use?\n",
            "  ❯ 1. JWT tokens\n",
            "       Stateless tokens in cookies\n",
            "    2. Other modules in the workspace\n",
            "    3. Type something.\n",
            "\n",
            "  Enter to select · ↑/↓ to navigate · Esc to cancel\n",
        ));

        let parsed = parse_claude_approval(SessionId(9), &screen)
            .ok_or("should parse AskUserQuestion dialog")?;
        assert_eq!(parsed.approval.kind, ApprovalKind::Question);
        assert_eq!(
            parsed.approval.title,
            "Which authentication method should we use?"
        );
        assert_eq!(parsed.approval.options.len(), 3);
        assert_eq!(parsed.approval.options[0].label, "JWT tokens");
        assert_eq!(
            parsed.approval.options[0].description.as_deref(),
            Some("Stateless tokens in cookies")
        );
        assert!(!parsed.approval.options[0].accepts_text);
        // "Other modules in the workspace" is a normal choice, NOT a write-in option.
        assert!(!parsed.approval.options[1].accepts_text);
        assert!(parsed.approval.options[2].accepts_text);

        let bytes = build_response_bytes(&parsed, 0, None, true).map_err(|e| e.to_string())?;
        assert_eq!(bytes, b"1");

        assert!(build_response_bytes(&parsed, 2, None, true).is_err());

        // Tabs and newlines are normalized to spaces so Tab never changes TUI focus.
        let custom = build_response_bytes(&parsed, 2, Some("OAuth2\tPKCE\nflow"), true)
            .map_err(|e| e.to_string())?;
        assert_eq!(custom, b"3\x1b[200~OAuth2 PKCE flow\x1b[201~\r");

        assert!(build_response_bytes(&parsed, 1, Some("extra"), true).is_err());
        Ok(())
    }

    #[test]
    fn rejects_false_positives_oversized_dialogs_and_active_work() -> Result<(), String> {
        // Real (y/n) prompt at the bottom parses cleanly.
        let yn = lines("Bash command: git push\nDo you want to proceed? (y/n)\n");
        let parsed = parse_claude_approval(SessionId(3), &yn).ok_or("should parse y/n")?;
        assert_eq!(parsed.approval.kind, ApprovalKind::Permission);
        assert_eq!(
            build_response_bytes(&parsed, 0, None, false).map_err(|e| e.to_string())?,
            b"y\r"
        );
        assert_eq!(
            build_response_bytes(&parsed, 1, None, false).map_err(|e| e.to_string())?,
            b"n\r"
        );

        // Prose mentioning (y/n) above an idle Claude input box MUST NOT parse as an approval.
        let idle_with_yn = lines(concat!(
            "● Checked the test: Do you want to proceed? (y/n)\n",
            "────────────────────────────────────────\n",
            "❯ Try \"refactor\"\n",
            "────────────────────────────────────────\n",
        ));
        assert!(parse_claude_approval(SessionId(3), &idle_with_yn).is_none());

        // Indented or bulleted (y/n) line at bottom MUST NOT parse as an approval.
        let bullet_yn = lines("● Do you want to proceed? (y/n)\n");
        assert!(parse_claude_approval(SessionId(3), &bullet_yn).is_none());

        // Numbered list without cursor (even with question text) MUST NOT parse.
        let no_cursor = lines(concat!(
            "Do you want to proceed?\n",
            "1. Yes\n",
            "2. No\n",
        ));
        assert!(parse_claude_approval(SessionId(3), &no_cursor).is_none());

        // Active spinner / esc to interrupt MUST NOT parse.
        let working = lines(concat!(
            "Do you want to proceed?\n",
            "❯ 1. Yes\n",
            "  2. No\n",
            "✻ Thinking… (esc to interrupt)\n",
        ));
        assert!(parse_claude_approval(SessionId(3), &working).is_none());

        // Oversized body (>2000 chars) refuses structured approval so hidden tails are never approved blindly.
        let huge_cmd = "x".repeat(MAX_BODY_CHARS + 50);
        let huge = lines(&format!(
            "────────────────────────────────────────\n\
             Bash command\n\
             {huge_cmd}\n\
             Do you want to proceed?\n\
             ❯ 1. Yes\n\
               2. No\n"
        ));
        assert!(parse_claude_approval(SessionId(3), &huge).is_none());
        Ok(())
    }
}
