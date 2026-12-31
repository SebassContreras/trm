//! The commands that act on one pane, from outside and from inside another one.

use std::{
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use trm_proto::{Layout, SplitAxis};

use crate::fixture::{Fixture, TIMEOUT, TRM, TestResult, code};

#[test]
fn ls_send_read_and_wait_work_from_outside() -> TestResult {
    let mut fx = Fixture::new()?;
    let (_, tab) = fx.project("proj")?;
    fx.pane(tab, "alpha")?;
    fx.pane(tab, "beta")?;

    let listed = fx.trm(&["ls", "--json"])?;
    let rows: serde_json::Value = serde_json::from_slice(&listed.stdout)?;
    let names: Vec<&str> = rows
        .as_array()
        .ok_or("ls --json is not an array")?
        .iter()
        .filter_map(|row| row["name"].as_str())
        .collect();
    assert_eq!(names, ["alpha", "beta"]);
    assert_eq!(rows[0]["project"], "proj");

    let sent = fx.trm(&["send", "proj/alpha", "echo sum-$((20+22))", "--enter"])?;
    assert_eq!(code(&sent), Some(0), "{sent:?}");
    fx.wait_for("alpha", "sum-42")?;
    assert!(!fx.read("beta")?.contains("sum-42"), "beta must not see it");

    // `wait --match` returns once the text is on screen, and times out with 4 otherwise.
    let matched = fx.trm(&["wait", "alpha", "--match", "sum-4\\d", "--timeout", "10"])?;
    assert_eq!(code(&matched), Some(0));
    let missed = fx.trm(&[
        "wait",
        "alpha",
        "--match",
        "never-printed",
        "--timeout",
        "1",
    ])?;
    assert_eq!(code(&missed), Some(4));

    // A quiet pane is idle.
    let idle = fx.trm(&["wait", "beta", "--idle", "0.3", "--timeout", "10"])?;
    assert_eq!(code(&idle), Some(0));

    // --raw sends control bytes; \x03 interrupts a running command.
    fx.trm(&["send", "beta", "sleep 300", "--enter"])?;
    fx.trm(&["send", "beta", "\\x03", "--raw"])?;
    fx.trm(&["send", "beta", "echo back-$((1+1))", "--enter"])?;
    fx.wait_for("beta", "back-2")?;

    // The shell ending is observable: start waiting first, the pane vanishes once it exits.
    let waiter = Command::new(TRM)
        .arg("--socket")
        .arg(&fx.socket)
        .args(["wait", "beta", "--exit", "--timeout", "10"])
        .spawn();
    let mut waiter = waiter?;
    thread::sleep(Duration::from_millis(500));
    fx.trm(&["send", "beta", "exit", "--enter"])?;
    assert_eq!(waiter.wait()?.code(), Some(0));
    Ok(())
}

#[test]
fn unknown_and_ambiguous_panes_have_their_own_exit_codes() -> TestResult {
    let mut fx = Fixture::new()?;
    let (_, tab) = fx.project("proj")?;
    fx.pane(tab, "twin")?;
    fx.pane(tab, "twin")?;
    assert_eq!(code(&fx.trm(&["read", "ghost"])?), Some(3));
    assert_eq!(code(&fx.trm(&["send", "999", "x"])?), Some(3));
    assert_eq!(code(&fx.trm(&["read", "twin"])?), Some(1));
    assert_eq!(code(&fx.trm(&["read", "@self"])?), Some(2));
    Ok(())
}

/// Like `trm ls | head`, when `head` ends before `trm` writes.
#[test]
fn a_reader_that_closes_the_pipe_early_is_not_an_error() -> TestResult {
    let mut fx = Fixture::new()?;
    let (_, tab) = fx.project("proj")?;
    fx.pane(tab, "alpha")?;
    fx.trm(&["send", "alpha", "echo some-output", "--enter"])?;
    fx.wait_for("alpha", "some-output")?;

    for args in [
        &["ls"][..],
        &["ls", "--json"],
        &["read", "alpha"],
        &["read", "alpha", "--json"],
    ] {
        let (reader, writer) = std::io::pipe()?;
        drop(reader);
        let out = Command::new(TRM)
            .arg("--socket")
            .arg(&fx.socket)
            .args(args)
            .stdout(writer)
            .stderr(Stdio::piped())
            .spawn()?
            .wait_with_output()?;
        let stderr = String::from_utf8(out.stderr.clone())?;
        assert_eq!((code(&out), stderr.as_str()), (Some(0), ""), "{args:?}");
    }
    Ok(())
}

#[test]
fn no_command_starts_a_stopped_pane() -> TestResult {
    let mut fx = Fixture::new()?;
    let (_, tab) = fx.project("proj")?;
    fx.pane(tab, "alpha")?;
    fx.restart_daemon()?;

    for args in [
        &["read", "alpha"][..],
        &["send", "alpha", "x"],
        &["wait", "alpha", "--idle", "0.1", "--timeout", "5"],
        &["wait", "alpha", "--match", "x", "--timeout", "5"],
    ] {
        let out = fx.trm(args)?;
        assert_eq!(code(&out), Some(1), "{args:?}: {out:?}");
        let stderr = String::from_utf8(out.stderr)?;
        assert!(stderr.contains("not running"), "{args:?}: {stderr}");
    }
    // Its shell already ended, which is what this one waits for.
    let ended = fx.trm(&["wait", "alpha", "--exit", "--timeout", "5"])?;
    assert_eq!(code(&ended), Some(0), "{ended:?}");
    assert!(!fx.conn.resolve("alpha")?.pane.running);
    Ok(())
}

#[test]
fn a_pane_can_control_another_pane_using_only_its_environment() -> TestResult {
    let mut fx = Fixture::new()?;
    let (_, tab) = fx.project("proj")?;
    let agent = fx.pane(tab, "agent")?;
    fx.pane(tab, "target")?;

    // The agent pane learns who it is and finds the daemon through its environment.
    fx.trm(&[
        "send",
        "agent",
        "echo ENV:$TRM_PANE_NAME:$TRM_PROJECT:$TRM_PANE_ID",
        "--enter",
    ])?;
    fx.wait_for("agent", &format!("ENV:agent:proj:{}", agent.0))?;

    // From inside `agent`, a plain `trm` (no flags) lists panes and types into `target`.
    fx.trm(&["send", "agent", "trm ls | grep -c running", "--enter"])?;
    fx.wait_for("agent", "\n2\n")?;
    fx.trm(&[
        "send",
        "agent",
        "trm send target 'echo from-$TRM_PANE_NAME' --enter",
        "--enter",
    ])?;
    // `target` runs the command in its own shell, so the expansion is its own name.
    fx.wait_for("target", "from-target")?;
    // `@self` reads the pane the command runs in.
    // (The bracket keeps the typed command line from matching its own pattern.)
    fx.trm(&[
        "send",
        "agent",
        "trm read @self | grep -c 'ENV:agen[t]:proj'",
        "--enter",
    ])?;
    fx.wait_for("agent", "\n1\n")?;
    Ok(())
}

#[test]
fn an_agent_opens_another_one_in_a_column_of_its_own_tab() -> TestResult {
    let mut fx = Fixture::new()?;
    let (_, tab) = fx.project("proj")?;
    let caller = fx.pane(tab, "caller")?;

    // No flags: the tab comes from the environment of the pane the command runs in.
    fx.trm(&[
        "send",
        "caller",
        "echo opened-$(trm open claude 'review \"this\" diff' --name helper)",
        "--enter",
    ])?;
    fx.wait_for("helper", "PROMPT:review \"this\" diff:")?;

    let helper = fx.conn.resolve("helper")?.pane;
    fx.wait_for("caller", &format!("opened-{}", helper.id.0))?;
    assert_eq!(helper.tab, tab);
    let tabs = fx.tabs()?;
    assert_eq!(tabs.len(), 1);
    assert_eq!(
        tabs[0].layout,
        Layout::equal_split(&[caller, helper.id], SplitAxis::Horizontal)
    );

    // The prompt can come from stdin, as `skills/trm` tells agents to send it.
    fx.trm(&[
        "send",
        "caller",
        "printf 'first line\\nsecond' | trm open claude - --model sonnet --effort medium --name piped",
        "--enter",
    ])?;
    fx.wait_for("piped", "PROMPT:first line\nsecond:")?;
    Ok(())
}

#[test]
fn open_can_use_a_new_tab_and_leaves_none_behind_when_it_fails() -> TestResult {
    let mut fx = Fixture::new()?;
    let (project, tab) = fx.project("proj")?;
    fx.pane(tab, "caller")?;

    let opened = fx.trm(&["open", "claude", "hello", "--new-tab", "--project", "proj"])?;
    assert_eq!(code(&opened), Some(0), "{opened:?}");
    let id = String::from_utf8(opened.stdout)?;
    fx.wait_for(id.trim(), "PROMPT:hello:")?;
    let pane = fx.conn.resolve(id.trim())?.pane;
    let tabs = fx.tabs()?;
    let new = tabs.iter().find(|t| t.id == pane.tab).ok_or("no new tab")?;
    assert_ne!(new.id, tab);
    assert_eq!((new.project, new.title.as_str()), (project, "claude"));

    // A shell is typed its command.
    let shell = fx.trm(&["open", "shell", "echo sum-$((20+22))", "--at", "caller"])?;
    let id = String::from_utf8(shell.stdout)?;
    fx.wait_for(id.trim(), "sum-42")?;

    // Outside the project: refused, without an empty tab left over.
    let refused = fx.trm(&["open", "claude", "--project", "proj", "--cwd", "/"])?;
    assert_eq!(code(&refused), Some(1), "{refused:?}");
    assert_eq!(fx.tabs()?.len(), 2);

    // Outside a pane there is no tab to default to.
    assert_eq!(code(&fx.trm(&["open", "shell"])?), Some(2));
    // One place only.
    let two = fx.trm(&["open", "shell", "--at", "caller", "--new-tab"])?;
    assert_eq!(code(&two), Some(2));
    Ok(())
}

#[test]
fn concurrent_senders_never_interleave_inside_a_line() -> TestResult {
    let mut fx = Fixture::new()?;
    let (_, tab) = fx.project("proj")?;
    fx.pane(tab, "sink")?;
    let out = fx.dir.path().join("sink.txt");
    fx.trm(&[
        "send",
        "sink",
        &format!("cat > {}", out.display()),
        "--enter",
    ])?;
    thread::sleep(Duration::from_millis(500));

    let senders: Vec<_> = ["A", "B"]
        .into_iter()
        .map(|tag| {
            let socket = fx.socket.clone();
            thread::spawn(move || -> Result<(), String> {
                let text: String = (0..100)
                    .map(|n| format!("{tag}-{n:03}-{}\n", "x".repeat(40)))
                    .collect();
                let mut child = Command::new(TRM)
                    .arg("--socket")
                    .arg(socket)
                    .args(["send", "sink", "-"])
                    .stdin(Stdio::piped())
                    .spawn()
                    .map_err(|e| e.to_string())?;
                let mut stdin = child.stdin.take().ok_or("no stdin")?;
                std::io::Write::write_all(&mut stdin, text.as_bytes())
                    .map_err(|e| e.to_string())?;
                drop(stdin);
                let status = child.wait().map_err(|e| e.to_string())?;
                if status.success() {
                    Ok(())
                } else {
                    Err("trm send failed".to_owned())
                }
            })
        })
        .collect();
    for sender in senders {
        sender.join().map_err(|_| "sender panicked")??;
    }
    fx.trm(&["send", "sink", "\\x04", "--raw"])?;

    let deadline = Instant::now() + TIMEOUT;
    let lines = loop {
        let text = std::fs::read_to_string(&out).unwrap_or_default();
        if text.lines().count() >= 200 || Instant::now() > deadline {
            break text;
        }
        thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(lines.lines().count(), 200, "{lines}");
    let bar = "x".repeat(40);
    for line in lines.lines() {
        let ok = ["A", "B"].iter().any(|tag| {
            line.strip_prefix(&format!("{tag}-"))
                .and_then(|rest| rest.split_once('-'))
                .is_some_and(|(n, tail)| n.len() == 3 && tail == bar)
        });
        assert!(ok, "corrupted line: {line:?}");
    }
    Ok(())
}

#[test]
fn agent_feed_launch_safe_prompt_and_stop_work_from_cli() -> TestResult {
    let mut fx = Fixture::new()?;
    let (_, _) = fx.project("proj")?;

    // Launch claude and agy in the existing project without attaching.
    let claude_out = fx.trm(&[
        "agent",
        "launch",
        "claude",
        "hello from cli",
        "--project",
        "proj",
        "--name",
        "c-cli",
    ])?;
    assert_eq!(code(&claude_out), Some(0), "{claude_out:?}");
    let claude_id = String::from_utf8(claude_out.stdout)?.trim().to_owned();
    fx.wait_for(&claude_id, "PROMPT:hello from cli:")?;

    let agy_out = fx.trm(&[
        "agent",
        "launch",
        "agy",
        "--project",
        "proj",
        "--name",
        "a-cli",
    ])?;
    assert_eq!(code(&agy_out), Some(0), "{agy_out:?}");
    let agy_id = String::from_utf8(agy_out.stdout)?.trim().to_owned();

    // Wait until agy is registered in the feed snapshot before counting live transitions.
    fx.trm(&["send", &agy_id, "agy:idle", "--enter"])?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let snap = fx.trm(&["agent", "feed", "--once", "--json"])?;
        let text = String::from_utf8(snap.stdout)?;
        if text.contains("\"agent\":\"agy\"") && text.contains("\"status\":\"idle\"") {
            break;
        }
        if Instant::now() >= deadline {
            return Err(format!("agy never appeared in feed snapshot: {text}").into());
        }
        thread::sleep(Duration::from_millis(50));
    }

    // Start streaming the agent feed and wait for its initial snapshot line before sending hooks.
    let mut feed_child = Command::new(TRM)
        .arg("--socket")
        .arg(&fx.socket)
        .args(["agent", "feed", "--json", "--count", "2", "--timeout", "15"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let feed_stdout_pipe = feed_child.stdout.take().ok_or("feed stdout not piped")?;
    let mut reader = std::io::BufReader::new(feed_stdout_pipe);
    let mut snapshot_line = String::new();
    std::io::BufRead::read_line(&mut reader, &mut snapshot_line)?;
    assert!(
        snapshot_line.contains("\"event\":\"snapshot\""),
        "{snapshot_line}"
    );

    fx.trm(&["send", &agy_id, "agy:working", "--enter"])?;
    fx.trm(&["send", &agy_id, "agy:waiting_shells", "--enter"])?;

    let mut rest = String::new();
    std::io::Read::read_to_string(&mut reader, &mut rest)?;
    let status = feed_child.wait()?;
    assert_eq!(status.code(), Some(0), "feed exited with {status:?}: {rest}");
    assert!(rest.contains("\"status\":\"working\""), "{rest}");
    assert!(rest.contains("\"status\":\"waiting-shells\""), "{rest}");

    // One-shot snapshot reports the running agent state without attaching.
    let once = fx.trm(&["agent", "feed", "--once", "--json"])?;
    assert_eq!(code(&once), Some(0), "{once:?}");
    let once_stdout = String::from_utf8(once.stdout)?;
    assert!(once_stdout.contains("\"event\":\"snapshot\""), "{once_stdout}");
    assert!(
        once_stdout.contains("\"status\":\"waiting-shells\""),
        "{once_stdout}"
    );

    // Safe prompt send delivers single-line text cleanly and refuses multi-line without bracketed paste.
    let sent = fx.trm(&["send", &claude_id, "single-safe-line", "--prompt"])?;
    assert_eq!(code(&sent), Some(0), "{sent:?}");
    fx.wait_for(&claude_id, "single-safe-line")?;
    let multi_refused = fx.trm(&["send", &claude_id, "line-one\nline-two", "--prompt"])?;
    assert_eq!(code(&multi_refused), Some(1), "{multi_refused:?}");

    // Forced stop needs confirmation without --yes (exit code 2), and succeeds with --yes.
    let no_yes = fx.trm(&["agent", "stop", &agy_id, "--force"])?;
    assert_eq!(code(&no_yes), Some(2), "{no_yes:?}");
    let killed = fx.trm(&["agent", "stop", &agy_id, "--force", "--yes"])?;
    assert_eq!(code(&killed), Some(0), "{killed:?}");

    // Restart daemon: stopped pane stays stopped for `agent feed --once`, `send --prompt`, and `agent stop`.
    fx.restart_daemon()?;
    let empty_feed = fx.trm(&["agent", "feed", "--once", "--json"])?;
    assert_eq!(code(&empty_feed), Some(0), "{empty_feed:?}");
    assert!(String::from_utf8(empty_feed.stdout)?.trim().is_empty());

    let stopped_send = fx.trm(&["send", "c-cli", "hi", "--prompt"])?;
    assert_eq!(code(&stopped_send), Some(1), "{stopped_send:?}");
    let stopped_stop = fx.trm(&["agent", "stop", "c-cli"])?;
    assert_eq!(code(&stopped_stop), Some(1), "{stopped_stop:?}");
    assert!(!fx.conn.resolve("c-cli")?.pane.running);
    Ok(())
}
