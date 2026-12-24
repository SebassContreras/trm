//! Antigravity CLI (`agy`) adapter: inline `--settings` status-line config, passive screen/banner
//! parsing, read-only settings/cmdline metadata, and `agy models` discovery.

use std::{
    path::Path,
    process::{Command, Stdio},
};

use trm_proto::{
    AgentModelInfo, AgentStatusLine,
    agent::{normalize_effort, strip_effort_suffix},
};

use super::{
    NativeDiskMeta, has_any_telemetry, json_escape, parse_cmdline_model_effort, statusline_command,
    strip_leading_block_glyphs,
};

pub(crate) fn parse_native_screen(screen: &[String]) -> Option<AgentStatusLine> {
    let mut info = AgentStatusLine::default();

    // 1. Native live bottom footer:
    //    `? for shortcuts                                accept-edits · Gemini Neon · high`
    for line in screen
        .iter()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(6)
    {
        if !line.contains('·') {
            continue;
        }
        let candidate = line
            .rsplit("  ")
            .find(|seg| seg.contains('·'))
            .unwrap_or(line)
            .trim();
        let parts: Vec<&str> = candidate
            .split('·')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let Some((effort_idx, effort)) = parts
            .iter()
            .enumerate()
            .skip(1)
            .find_map(|(idx, part)| normalize_effort(part).map(|e| (idx, e)))
        else {
            continue;
        };
        let raw_model = parts[effort_idx - 1];
        let model = strip_effort_suffix(raw_model)
            .map(|(m, _)| m)
            .unwrap_or(raw_model);
        if model.is_empty() {
            continue;
        }
        info.model = Some(model.to_owned());
        info.effort = Some(effort.to_owned());
        if effort_idx >= 2 && !parts[effort_idx - 2].contains("shortcuts") {
            info.cycle_mode = Some(parts[effort_idx - 2].to_owned());
        }
        return Some(info);
    }

    // 2. Native startup banner:
    //    `Antigravity CLI 1.6.2` followed within a few lines by `Gemini Hydrogen (Medium)`.
    if let Some(banner_idx) = screen.iter().position(|l| l.contains("Antigravity CLI")) {
        for line in screen.iter().skip(banner_idx + 1).take(5) {
            let stripped = strip_leading_block_glyphs(line);
            if let Some((model, effort)) = strip_effort_suffix(stripped) {
                info.model = Some(model.to_owned());
                info.effort = Some(effort.to_owned());
                break;
            }
        }
    }

    has_any_telemetry(&info).then_some(info)
}

pub(crate) fn read_native_meta(home: Option<&Path>, cmdline: &[u8]) -> Option<NativeDiskMeta> {
    let mut info = AgentStatusLine::default();
    let (flag_model, flag_effort) = parse_cmdline_model_effort(cmdline);
    if let Some(raw) = flag_model {
        apply_model_string(&mut info, &raw);
    }
    if info.effort.is_none() {
        info.effort = flag_effort;
    }

    if (info.model.is_none() || info.effort.is_none())
        && let Some(home) = home
        && let Ok(raw) = std::fs::read_to_string(home.join(".gemini/antigravity-cli/settings.json"))
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
        && let Some(m) = val.get("model").and_then(serde_json::Value::as_str)
    {
        apply_model_string(&mut info, m);
    }

    has_any_telemetry(&info).then_some(NativeDiskMeta {
        info,
        from_live_session: false,
    })
}

fn apply_model_string(info: &mut AgentStatusLine, raw: &str) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Some((model, effort)) = strip_effort_suffix(trimmed) {
        if info.model.is_none() {
            info.model = Some(model.to_owned());
        }
        if info.effort.is_none() {
            info.effort = Some(effort.to_owned());
        }
    } else if info.model.is_none() {
        info.model = Some(trimmed.to_owned());
    }
}

/// Inline `--settings` JSON instructing `agy` to report status line telemetry to `trm`,
/// while preserving any existing `statusLine.command` via `--wrap` (or keeping `agy`'s
/// built-in footer visible via `stack_with_default` when no custom status line is set).
pub fn statusline_settings(trm_exe: &Path, existing_statusline: Option<&str>) -> String {
    let sl = json_escape(&statusline_command(trm_exe, "agy", existing_statusline));
    if existing_statusline
        .map(str::trim)
        .is_some_and(|s| !s.is_empty())
    {
        format!(r#"{{"statusLine":{{"type":"command","command":"{sl}"}}}}"#)
    } else {
        format!(
            r#"{{"statusLine":{{"type":"command","command":"{sl}","stack_with_default":true}}}}"#
        )
    }
}

pub(crate) fn detect_models() -> Vec<AgentModelInfo> {
    let output = Command::new("agy")
        .arg("models")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    match output {
        Ok(out) if out.status.success() => parse_models(&String::from_utf8_lossy(&out.stdout)),
        _ => Vec::new(),
    }
}

/// Parses `agy models` stdout (`<id>\t<label>` per line, ignoring status lines).
pub fn parse_models(stdout: &str) -> Vec<AgentModelInfo> {
    let mut models = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        let Some((id, label)) = trimmed.split_once('\t') else {
            continue;
        };
        let id = id.trim();
        let label = label.trim();
        if id.is_empty() || id.contains(' ') {
            continue;
        }
        models.push(AgentModelInfo {
            id: id.to_owned(),
            label: if label.is_empty() {
                id.to_owned()
            } else {
                label.to_owned()
            },
        });
    }
    models
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{NativeMetaCache, read_native_meta};
    use trm_proto::AgentKind;

    fn screen(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn parse_agy_models_skips_status_lines_and_keeps_id_and_label() {
        let out = "Fetching available models...\n\ngemini-4-neon-high\tGemini Neon (High)\nclaude-sonnet-5-5-medium\tClaude Sonnet 5.5 (Medium)\n";
        let models = parse_models(out);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "gemini-4-neon-high");
        assert_eq!(models[0].label, "Gemini Neon (High)");
        assert_eq!(models[1].id, "claude-sonnet-5-5-medium");
    }

    #[test]
    fn agy_statusline_settings_stacks_default_only_when_unwrapped() {
        let trm = Path::new("/usr/local/bin/trm");
        let unwrapped = statusline_settings(trm, None);
        assert!(unwrapped.contains(r#""stack_with_default":true"#));
        let wrapped = statusline_settings(trm, Some("~/.gemini/antigravity-cli/sl.sh"));
        assert!(!wrapped.contains("stack_with_default"));
        assert!(wrapped.contains("--wrap"));
    }

    #[test]
    fn parses_agy_native_footer_and_banner_without_statusline() -> Result<(), String> {
        let footer_lines = screen(
            "────────────────────────────────────────\n\
             > Accept-edits mode: file edits auto-approved\n\
             ────────────────────────────────────────\n\
             ? for shortcuts                                accept-edits · Gemini Neon · high",
        );
        let parsed = parse_native_screen(&footer_lines).ok_or("should parse AGY footer")?;
        assert_eq!(parsed.model.as_deref(), Some("Gemini Neon"));
        assert_eq!(parsed.effort.as_deref(), Some("high"));
        assert_eq!(parsed.cycle_mode.as_deref(), Some("accept-edits"));

        let footer_with_tasks = screen(
            "? for shortcuts   accept-edits · Gemini Neon · high · 1 task(s) · /tasks",
        );
        let parsed =
            parse_native_screen(&footer_with_tasks).ok_or("should parse AGY footer with tasks")?;
        assert_eq!(parsed.model.as_deref(), Some("Gemini Neon"));
        assert_eq!(parsed.effort.as_deref(), Some("high"));
        assert_eq!(parsed.cycle_mode.as_deref(), Some("accept-edits"));

        let banner_only = screen(
            "      ▄▀▀▄        Antigravity CLI 1.6.2\n\
             \x20    ▀▀▀▀▀▀       user@example.com (Google AI Pro)\n\
             \x20    ▀▀▀▀▀▀▀▀      Gemini Hydrogen (Medium)\n\
             \x20  ▄▀▀    ▀▀▄     ~/code/trm",
        );
        let parsed = parse_native_screen(&banner_only).ok_or("should parse AGY banner")?;
        assert_eq!(parsed.model.as_deref(), Some("Gemini Hydrogen"));
        assert_eq!(parsed.effort.as_deref(), Some("medium"));
        Ok(())
    }

    #[test]
    fn reads_agy_settings_fallback_and_cmdline_flags() -> Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let agy_dir = home.path().join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&agy_dir)?;
        std::fs::write(
            agy_dir.join("settings.json"),
            r#"{"model":"Gemini Neon (High)"}"#,
        )?;

        let mut cache = NativeMetaCache::default();
        let meta = read_native_meta(AgentKind::Agy, 100, b"agy\0", Some(home.path()), &mut cache)
            .ok_or("agy settings fallback")?;
        assert!(!meta.from_live_session);
        assert_eq!(meta.info.model.as_deref(), Some("Gemini Neon"));
        assert_eq!(meta.info.effort.as_deref(), Some("high"));

        let mut cache2 = NativeMetaCache::default();
        let flag_meta = read_native_meta(
            AgentKind::Agy,
            101,
            b"agy\0--model\0Gemini Hydrogen (Low)\0",
            Some(home.path()),
            &mut cache2,
        )
        .ok_or("agy flag override")?;
        assert_eq!(flag_meta.info.model.as_deref(), Some("Gemini Hydrogen"));
        assert_eq!(flag_meta.info.effort.as_deref(), Some("low"));
        Ok(())
    }
}
