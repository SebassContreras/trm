//! Keeps `web/src/types/generated.ts` in lockstep with `trm-proto` and `trm-web/src/api.rs`.
//!
//! Regenerate with: `TRM_UPDATE_WEB_TYPES=1 cargo test -p trm-web --test ts_types`.

use std::{error::Error, fs, path::PathBuf};

use trm_web::{
    api::{
        AgentModelDto, AgentUsageDto, ApiErrorBody, ApprovalOptionDto, ChatEntryDto,
        CommandRunDto, CommandRunStatusDto, CronCommandDto, CronJobDto, CronOverviewDto,
        CronRunDto, DaemonListDto, DaemonNodeDto, DoneAlertDto, GitChangeDto, GitStatusDto,
        GitSummaryDto, LaunchAgentResponse, PaneChatDto, PaneDto, PendingApprovalDto, ProcessDto,
        ProjectDto, PushConfigDto, RunCronResponse, SnippetDto, SseEvent, StatusLineDto, TabDto,
        UsageGroupDto, UsageWindowDto, WorkspaceSnapshot,
    },
    ts_gen::render_typescript,
};

#[test]
fn generated_typescript_types_match_trm_proto() -> Result<(), Box<dyn Error>> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../web/src/types/generated.ts");
    let expected = render_typescript();

    if std::env::var_os("TRM_UPDATE_WEB_TYPES").is_some() {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&path, &expected)?;
        return Ok(());
    }

    let actual = fs::read_to_string(&path).map_err(|e| {
        format!(
            "cannot read {}: {e}\nGenerate it with: TRM_UPDATE_WEB_TYPES=1 cargo test -p trm-web --test ts_types",
            path.display()
        )
    })?;
    if actual != expected {
        return Err(
            "web/src/types/generated.ts is out of date.\nUpdate it with: TRM_UPDATE_WEB_TYPES=1 cargo test -p trm-web --test ts_types"
                .into(),
        );
    }
    Ok(())
}

/// Verifies every serialized field name in `api.rs` DTOs appears in `generated.ts`,
/// catching struct field renames or additions even when enums did not change.
#[test]
fn serialized_dto_keys_exist_in_generated_typescript() -> Result<(), Box<dyn Error>> {
    let ts = render_typescript();
    let sample = WorkspaceSnapshot {
        daemon_id: "local".to_owned(),
        daemon_connected: true,
        daemon_error: None,
        projects: vec![ProjectDto {
            id: 1,
            name: "p".to_owned(),
            root: "/p".to_owned(),
        }],
        tabs: vec![TabDto {
            id: 1,
            project: 1,
            title: "t".to_owned(),
        }],
        panes: vec![PaneDto {
            id: 1,
            tab: 1,
            name: "pane".to_owned(),
            running: true,
            agent: Some("claude".to_owned()),
            agent_status: Some("working".to_owned()),
            status_line: Some(StatusLineDto {
                model: Some("Opus".to_owned()),
                effort: Some("high".to_owned()),
                cycle_mode: Some("auto".to_owned()),
            }),
            foreground_cmd: Some("claude".to_owned()),
            pending_approval: Some(PendingApprovalDto {
                session: 1,
                agent: "claude".to_owned(),
                kind: "permission".to_owned(),
                fingerprint: "0123456789abcdef".to_owned(),
                title: "Do you want to proceed?".to_owned(),
                body: Some("cargo test".to_owned()),
                options: vec![ApprovalOptionDto {
                    index: 0,
                    label: "Yes".to_owned(),
                    description: None,
                    accepts_text: false,
                }],
            }),
        }],
        alerts: vec![DoneAlertDto {
            id: 1,
            session: 1,
            project: "p".to_owned(),
            tab: "t".to_owned(),
            pane: "pane".to_owned(),
            agent: "claude".to_owned(),
            status: "idle".to_owned(),
            at: 0,
        }],
    };
    let chat = PaneChatDto {
        session: 1,
        agent: Some("claude".to_owned()),
        entries: vec![ChatEntryDto {
            index: 0,
            role: "tool".to_owned(),
            text: "Bash: cargo test".to_owned(),
            tool_name: Some("Bash".to_owned()),
            tool_detail: Some("{}".to_owned()),
            is_error: false,
            timestamp: Some("2026-12-31T10:00:00Z".to_owned()),
        }],
        truncated: false,
        fallback_screen: Some(vec!["$".to_owned()]),
    };
    let launched = LaunchAgentResponse {
        pane: sample.panes[0].clone(),
        tab: sample.tabs[0].clone(),
    };
    let model = AgentModelDto {
        id: "sonnet".to_owned(),
        label: "Sonnet".to_owned(),
    };
    let err_body = ApiErrorBody {
        error: "draft".to_owned(),
        code: Some("draft_detected".to_owned()),
        preview: Some("hi".to_owned()),
    };
    let snippet = SnippetDto {
        id: 1,
        title: "t".to_owned(),
        text: "body".to_owned(),
    };
    let cmd_run = CommandRunDto {
        id: 1,
        daemon_id: "local".to_owned(),
        command_id: 1,
        title: "test".to_owned(),
        command: "cargo test".to_owned(),
        project: 1,
        project_name: "p".to_owned(),
        status: CommandRunStatusDto::Running,
        exit_code: None,
        output: String::new(),
        started_at: 0,
        finished_at: None,
    };
    let proc_dto = ProcessDto {
        session: 1,
        pid: 123,
        project: "p".to_owned(),
        tab: "t".to_owned(),
        pane_name: "pane".to_owned(),
        started: 0,
        agent: Some("claude".to_owned()),
        agent_status: Some("idle".to_owned()),
        foreground_cmd: Some("claude".to_owned()),
        subscribers: 0,
        state: "running".to_owned(),
    };
    let git_status = GitStatusDto {
        project: 1,
        session: None,
        branch: Some("main".to_owned()),
        summary: Some(GitSummaryDto {
            worktree: None,
            branch: Some("main".to_owned()),
            detached_oid: None,
            default_branch: Some("main".to_owned()),
            dirty_count: 1,
            stash: 0,
            has_upstream: true,
            ahead: 1,
            behind: 0,
            non_default_branch: false,
        }),
        changes: vec![GitChangeDto {
            path: "a.rs".to_owned(),
            old_path: None,
            staged: Some("modified".to_owned()),
            unstaged: None,
        }],
        truncated: false,
    };
    let cron_overview = CronOverviewDto {
        timezone: "UTC".to_owned(),
        jobs: vec![CronJobDto {
            id: 1,
            project: Some(1),
            name: "j".to_owned(),
            schedule: "every 30m".to_owned(),
            command: CronCommandDto::Agent {
                agent: "claude".to_owned(),
                prompt: "hi".to_owned(),
                model: None,
                effort: None,
                permission: Some("standard".to_owned()),
            },
            mode: "background".to_owned(),
            enabled: true,
            next_run: Some(100),
        }],
    };
    let cron_run = CronRunDto {
        id: 1,
        job: 1,
        started: 0,
        finished: Some(1),
        status: "succeeded".to_owned(),
        exit_code: Some(0),
        summary: "ok".to_owned(),
        pane: None,
        artifact_count: 0,
    };
    let run_cron_res = RunCronResponse { run: 1 };
    let usage = AgentUsageDto {
        agent: "claude".to_owned(),
        groups: vec![UsageGroupDto {
            name: "all".to_owned(),
            windows: vec![UsageWindowDto {
                kind: "session".to_owned(),
                remaining_percent: 80,
                resets_at: Some(100),
            }],
        }],
        read_at: 0,
    };
    let daemons = DaemonListDto {
        active_id: "local".to_owned(),
        daemons: vec![DaemonNodeDto {
            id: "local".to_owned(),
            name: "Local".to_owned(),
            kind: "local".to_owned(),
            active: true,
            connected: Some(true),
            error: None,
        }],
    };
    let push_cfg = PushConfigDto {
        enabled: true,
        vapid_public_key: "BEl92...".to_owned(),
        subscription_count: 1,
    };
    let events = [
        serde_json::to_value(SseEvent::Snapshot(sample))?,
        serde_json::to_value(chat)?,
        serde_json::to_value(launched)?,
        serde_json::to_value(model)?,
        serde_json::to_value(err_body)?,
        serde_json::to_value(snippet)?,
        serde_json::to_value(cmd_run)?,
        serde_json::to_value(proc_dto)?,
        serde_json::to_value(git_status)?,
        serde_json::to_value(cron_overview)?,
        serde_json::to_value(cron_run)?,
        serde_json::to_value(run_cron_res)?,
        serde_json::to_value(usage)?,
        serde_json::to_value(daemons)?,
        serde_json::to_value(push_cfg)?,
        serde_json::to_value(SseEvent::AgentStatus {
            session: 1,
            agent: "claude".to_owned(),
            status: "working".to_owned(),
        })?,
        serde_json::to_value(SseEvent::StatusLine {
            session: 1,
            status_line: StatusLineDto {
                model: None,
                effort: None,
                cycle_mode: None,
            },
        })?,
        serde_json::to_value(SseEvent::ApprovalChanged {
            session: 1,
            approval: None,
        })?,
        serde_json::to_value(SseEvent::AlertAcked { id: None })?,
        serde_json::to_value(SseEvent::DaemonStatus {
            connected: false,
            error: None,
        })?,
    ];
    fn check_keys(val: &serde_json::Value, ts: &str) {
        match val {
            serde_json::Value::Object(map) => {
                for (k, v) in map {
                    assert!(
                        ts.contains(&format!("{k}:")) || ts.contains(&format!("{k}?:")),
                        "serialized field {k:?} missing from generated.ts"
                    );
                    check_keys(v, ts);
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    check_keys(item, ts);
                }
            }
            _ => {}
        }
    }
    for ev in &events {
        check_keys(ev, &ts);
    }
    Ok(())
}
