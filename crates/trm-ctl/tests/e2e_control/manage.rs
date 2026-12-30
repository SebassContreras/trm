//! The commands that manage tabs, projects, scheduled jobs and the rest.

use std::{
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

use serde_json::json;

use crate::fixture::{Fixture, TIMEOUT, TestResult, code};

#[test]
fn closing_asks_only_if_something_runs() -> TestResult {
    let mut fx = Fixture::new()?;
    let (_, tab) = fx.project("proj")?;
    for name in ["busy", "quiet"] {
        fx.pane(tab, name)?;
    }
    fx.ok(&["send", "busy", "echo ready-$((1+1)); sleep 300", "--enter"])?;
    fx.wait_for("busy", "ready-2")?;
    let deadline = Instant::now() + TIMEOUT;
    while fx.json(&["ls", "--json"])?[0]["command"] != "sleep 300" {
        assert!(Instant::now() < deadline, "sleep is not listed");
        thread::sleep(Duration::from_millis(50));
    }

    // Without a terminal to ask on, it says what would happen and does nothing.
    for args in [
        &["close", "busy"][..],
        &["tab", "close", "main"],
        &["project", "close", "proj"],
        &["project", "rm", "proj"],
    ] {
        let refused = fx.trm(args)?;
        assert_eq!(code(&refused), Some(2), "{args:?}");
        assert!(String::from_utf8(refused.stderr)?.contains("--yes"));
    }
    let refused = String::from_utf8(fx.trm(&["close", "busy"])?.stderr)?;
    assert!(refused.contains("(proj/busy) and ends sleep"), "{refused}");
    assert_eq!(
        fx.json(&["ls", "--json"])?.as_array().map(Vec::len),
        Some(2)
    );

    // An idle shell is nothing to lose.
    fx.ok(&["close", "quiet"])?;
    assert_eq!(code(&fx.trm(&["read", "quiet"])?), Some(3));
    fx.ok(&["tab", "rename", "main", "renamed"])?;
    let tabs = fx.json(&["tab", "ls", "--json"])?;
    assert_eq!(tabs[0]["title"], "renamed");
    assert_eq!(tabs[0]["panes"].as_array().map(Vec::len), Some(1));
    fx.ok(&["tab", "close", "proj/renamed", "--yes"])?;
    assert_eq!(fx.json(&["tab", "ls", "--json"])?, json!([]));
    Ok(())
}

#[test]
fn a_closed_pane_that_does_not_end_is_listed_and_can_be_killed() -> TestResult {
    let mut fx = Fixture::new()?;
    let (_, tab) = fx.project("proj")?;
    let id = fx.pane(tab, "stubborn")?.0.to_string();
    // Closing hangs up first, which this ignores, and kills a moment later.
    fx.ok(&[
        "send",
        &id,
        "trap '' HUP; echo ready-$((1+1)); sleep 300",
        "--enter",
    ])?;
    fx.wait_for(&id, "ready-2")?;
    fx.ok(&["close", &id, "--yes"])?;

    let listed = fx.json(&["ls", "--json"])?;
    if let Some(row) = listed.as_array().and_then(|rows| rows.first()) {
        assert_eq!(
            (&row["state"], &row["name"]),
            (&json!("closing"), &json!("stubborn"))
        );
        // 3 if it ended in between.
        let killed = fx.trm(&["close", &id])?;
        assert!(matches!(code(&killed), Some(0 | 3)), "{killed:?}");
    }
    let deadline = Instant::now() + TIMEOUT;
    while fx.json(&["ls", "--json"])? != json!([]) {
        assert!(Instant::now() < deadline, "it never ended");
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

#[test]
fn a_project_is_added_filled_closed_opened_again_and_removed() -> TestResult {
    let fx = Fixture::new()?;
    let root = fx.dir.path().canonicalize()?.join("work");
    std::fs::create_dir(&root)?;
    let dir = root.to_str().ok_or("not UTF-8")?;

    let id = fx.ok(&["project", "add", dir])?;
    let projects = fx.json(&["project", "ls", "--json"])?;
    assert_eq!(projects[0]["id"].to_string(), id);
    assert_eq!(
        (&projects[0]["name"], &projects[0]["root"]),
        (&json!("work"), &json!(dir))
    );

    // It has no pane to open another one next to.
    let pane = fx.ok(&[
        "open",
        "claude",
        "hi",
        "--project",
        "work",
        "--name",
        "first",
    ])?;
    fx.wait_for(&pane, "PROMPT:hi:")?;
    let panes = fx.json(&["ls", "--json"])?;
    assert_eq!(
        (&panes[0]["project"], &panes[0]["tab_title"]),
        (&json!("work"), &json!("first"))
    );

    fx.ok(&["project", "close", "work", "--yes"])?;
    assert_eq!(fx.json(&["project", "ls", "--json"])?, json!([]));
    assert_eq!(fx.ok(&["project", "add", dir])?, id);
    assert_eq!(fx.json(&["ls", "--json"])?[0]["name"], "first");

    fx.ok(&["project", "rm", "work", "--yes"])?;
    assert_eq!(fx.json(&["project", "ls", "--json"])?, json!([]));
    assert!(root.is_dir());
    Ok(())
}

#[test]
fn wait_says_how_an_agent_stopped() -> TestResult {
    let mut fx = Fixture::new()?;
    let (_, tab) = fx.project("proj")?;
    fx.pane(tab, "caller")?;
    let agent = fx.ok(&["open", "agy", "--at", "caller"])?;
    let wait = ["wait", &agent, "--agent", "--timeout", "20"];
    let status = |expected: &str| -> TestResult {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let row = &fx.json(&["ls", "--json"])?[1];
            if row["agent"] == "agy" && row["agent_status"] == expected {
                return Ok(());
            }
            assert!(Instant::now() < deadline, "never {expected}: {row}");
            thread::sleep(Duration::from_millis(50));
        }
    };

    assert_eq!(fx.ok(&wait)?, "idle");
    fx.ok(&["send", &agent, "agy:working", "--enter"])?;
    status("working")?;
    let still = fx.trm(&["wait", &agent, "--agent", "--timeout", "3"])?;
    assert_eq!(code(&still), Some(4));

    // It goes on by itself when they finish, so it has not stopped.
    for (event, name) in [
        ("agy:waiting_subagents", "waiting-subagents"),
        ("agy:waiting_shells", "waiting-shells"),
    ] {
        fx.ok(&["send", &agent, event, "--enter"])?;
        status(name)?;
        let still = fx.trm(&["wait", &agent, "--agent", "--timeout", "3"])?;
        assert_eq!(code(&still), Some(4));
    }

    fx.ok(&["send", &agent, "agy:waiting_approval", "--enter"])?;
    status("waiting-approval")?;
    assert_eq!(fx.ok(&wait)?, "waiting-approval");
    Ok(())
}

/// Waits for the latest run of `job` to end and returns it.
fn finished_run(fx: &Fixture, job: &str) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let runs = fx.json(&["cron", "runs", job, "--limit", "1", "--json"])?;
        if runs[0]["status"] != "running" {
            return Ok(runs[0].clone());
        }
        if Instant::now() > deadline {
            return Err(format!("still running: {runs}").into());
        }
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_job_is_scheduled_edited_run_and_deleted() -> TestResult {
    let mut fx = Fixture::new()?;
    fx.project("proj")?;
    let job = fx.ok(&[
        "cron",
        "add",
        "nightly",
        "shell",
        "echo first",
        "--schedule",
        "daily 03:00",
        "--project",
        "proj",
    ])?;
    fx.ok(&["cron", "edit", "proj/nightly", "--text", "echo second"])?;
    let listed = fx.json(&["cron", "ls", "--json"])?;
    assert_eq!(listed[0]["command"], "echo second");
    assert_eq!(listed[0]["schedule"], "daily 03:00");
    assert_eq!(listed[0]["runs_in"], "background");

    let run = fx.ok(&["cron", "run", &job])?;
    let ended = finished_run(&fx, "nightly")?;
    assert_eq!(
        (ended["id"].to_string(), &ended["status"]),
        (run.clone(), &json!("succeeded"))
    );
    assert!(fx.ok(&["cron", "log", &run])?.contains("second"));

    let file = "echo hi > \"$TRM_CRON_ARTIFACTS_DIR\"/report.txt";
    fx.ok(&["cron", "edit", "nightly", "--text", file])?;
    fx.ok(&["cron", "run", "nightly"])?;
    let ended = finished_run(&fx, "nightly")?;
    assert_eq!(ended["artifacts"], 1, "{ended}");
    let folder = format!(
        "{}/artifacts",
        ended["run_dir"].as_str().ok_or("no folder")?
    );
    assert!(Path::new(&folder).join("report.txt").is_file());
    assert!(fx.ok(&["cron", "runs"])?.contains(&folder));

    fx.ok(&["cron", "disable", "nightly"])?;
    assert_eq!(fx.json(&["cron", "ls", "--json"])?[0]["enabled"], false);
    fx.ok(&["cron", "enable", "nightly"])?;
    assert_eq!(fx.json(&["cron", "ls", "--json"])?[0]["enabled"], true);

    fx.ok(&["cron", "edit", "nightly", "--text", "sleep 300"])?;
    let run = fx.ok(&["cron", "run", "nightly"])?;
    fx.ok(&["cron", "kill", &run, "--yes"])?;
    assert_eq!(finished_run(&fx, "nightly")?["status"], "failed");
    assert_eq!(code(&fx.trm(&["cron", "kill", "999", "--yes"])?), Some(3));

    assert_eq!(code(&fx.trm(&["cron", "rm", "nightly"])?), Some(2));
    fx.ok(&["cron", "rm", "nightly", "--yes"])?;
    assert_eq!(fx.json(&["cron", "ls", "--json"])?, json!([]));
    Ok(())
}

#[test]
fn agent_jobs_take_their_options_and_refuse_the_useless_ones() -> TestResult {
    let fx = Fixture::new()?;
    let add = |name, rest: &[&str]| {
        let args = [
            "cron",
            "add",
            name,
            "opencode",
            "do it",
            "--schedule",
            "every 9h",
            "--global",
        ];
        fx.trm(&[&args, rest].concat())
    };
    // In the background opencode takes a model and plan mode, unlike in a pane.
    let added = add("plan", &["--model", "x/y", "--mode", "plan"])?;
    assert_eq!(code(&added), Some(0), "{added:?}");
    for rest in [&["--effort", "low"][..], &["--mode", "accept-edits"]] {
        assert_eq!(code(&add("bad", rest)?), Some(2), "{rest:?}");
    }
    // An edit keeps what it does not name.
    fx.ok(&["cron", "edit", "plan", "--text", "do more"])?;
    let job = &fx.json(&["cron", "ls", "--json"])?[0];
    assert_eq!(job["project"], json!(null));
    assert_eq!(
        job["command"],
        "opencode run --standalone --agent plan --model x/y -- 'do more'"
    );
    // A change that would make the options it has useless is refused.
    assert_eq!(
        code(&fx.trm(&["cron", "edit", "plan", "--in", "pane"])?),
        Some(2)
    );

    assert_eq!(fx.ok(&["cron", "timezone"])?, "Europe/Madrid");
    assert_eq!(fx.ok(&["cron", "timezone", "UTC"])?, "UTC");
    assert_eq!(code(&fx.trm(&["cron", "timezone", "Nowhere"])?), Some(1));
    Ok(())
}

#[test]
fn a_template_copies_the_panes_of_a_project_to_another() -> TestResult {
    let mut fx = Fixture::new()?;
    let (_, tab) = fx.project("proj")?;
    fx.pane(tab, "editor")?;
    let other = fx.dir.path().join("other");
    std::fs::create_dir(&other)?;
    fx.ok(&["project", "add", other.to_str().ok_or("not UTF-8")?])?;

    assert_eq!(code(&fx.trm(&["template", "show"])?), Some(1));
    fx.ok(&["template", "save", "--project", "proj"])?;
    let saved = fx.json(&["template", "show", "--json"])?;
    assert_eq!(
        saved,
        json!([{ "tab_title": "main", "name": "editor", "command": null }])
    );
    // The second time there is something to lose.
    let again = fx.trm(&["template", "save", "--project", "proj"])?;
    assert_eq!(code(&again), Some(2));

    let applied = fx.ok(&["template", "apply", "--project", "other"])?;
    assert!(applied.contains("editor  running"), "{applied}");
    fx.conn.resolve("other/editor")?;
    Ok(())
}

#[test]
fn a_worktree_is_created_and_a_pane_opens_in_it() -> TestResult {
    let fx = Fixture::new()?;
    let repo = fx.dir.path().canonicalize()?.join("repo");
    std::fs::create_dir(&repo)?;
    for args in [
        &["init", "-q", "-b", "main"][..],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@localhost",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "first",
        ],
    ] {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()?
                .success()
        );
    }
    fx.ok(&["project", "add", repo.to_str().ok_or("not UTF-8")?])?;

    let path = fx.ok(&["worktree", "add", "fix", "--project", "repo"])?;
    let pane = fx.ok(&["open", "claude", "hi", "--project", "repo", "--cwd", &path])?;
    fx.wait_for(&pane, &format!("PROMPT:hi:{path}"))?;
    Ok(())
}
