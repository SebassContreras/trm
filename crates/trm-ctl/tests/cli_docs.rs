//! Keeps the documents in step with the commands. The reference in `README.md` is generated from
//! them; what is written by hand, there and in the `trm` skill, may only name what exists.
//!
//! After changing a command: `TRM_UPDATE_DOCS=1 cargo test -p trm-ctl --test cli_docs`.

use std::{collections::BTreeSet, error::Error, fmt::Write as _, fs, path::PathBuf};

use clap::{Arg, Command, CommandFactory as _};
use regex::Regex;
use trm_ctl::Cli;

type TestResult = Result<(), Box<dyn Error>>;

const BEGIN: &str = "<!-- BEGIN GENERATED REFERENCE: do not edit by hand -->\n";
const END: &str = "<!-- END GENERATED REFERENCE -->\n";
const UPDATE: &str = "TRM_UPDATE_DOCS=1 cargo test -p trm-ctl --test cli_docs";

fn repo_file(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

fn cli() -> Command {
    let mut cli = Cli::command();
    cli.build();
    cli
}

/// Every command that does something, as `(full name, command)`.
fn commands<'a>(parent: &'a Command, prefix: &str) -> Vec<(String, &'a Command)> {
    parent
        .get_subcommands()
        .filter(|command| command.get_name() != "help")
        .flat_map(|command| {
            let name = format!("{prefix} {}", command.get_name());
            if command.has_subcommands() {
                commands(command, &name)
            } else {
                vec![(name, command)]
            }
        })
        .collect()
}

/// The arguments of its own: not `--help`, nor `--socket`, which every command takes.
fn arguments(command: &Command) -> impl Iterator<Item = &Arg> {
    command
        .get_arguments()
        .filter(|arg| !arg.is_global_set() && arg.get_id() != "help")
}

/// clap drops the full stop at the end of a help text.
fn sentence(help: impl ToString) -> String {
    let text = help.to_string();
    let end = if text.ends_with('.') { "" } else { "." };
    // Otherwise Markdown takes them for its own.
    format!("{text}{end}")
        .replace('\\', "\\\\")
        .replace('|', "\\|")
}

fn describe(arg: &Arg) -> String {
    let mut text = arg.get_help().map(sentence).unwrap_or_default();
    let values: Vec<String> = arg
        .get_possible_values()
        .iter()
        .map(|value| format!("`{}`", value.get_name()))
        .collect();
    if !values.is_empty() && arg.get_action().takes_values() {
        let _ = write!(text, " One of {}.", values.join(", "));
    }
    let defaults: Vec<_> = arg
        .get_default_values()
        .iter()
        .map(|value| value.to_string_lossy())
        .collect();
    if !defaults.is_empty() && arg.get_action().takes_values() {
        let _ = write!(text, " Default: `{}`.", defaults.join(","));
    }
    text
}

fn argument_name(arg: &Arg) -> String {
    let value = arg
        .get_value_names()
        .filter(|_| arg.get_action().takes_values())
        .map(|names| names.join(" "));
    match (arg.get_long(), arg.get_short(), value) {
        (Some(long), Some(short), None) => format!("--{long}, -{short}"),
        (Some(long), _, Some(value)) => format!("--{long} {value}"),
        (Some(long), None, None) => format!("--{long}"),
        (None, _, value) => value.unwrap_or_else(|| arg.get_id().to_string()),
    }
}

fn reference(cli: &Command) -> Result<String, Box<dyn Error>> {
    let mut out = String::new();
    let all = commands(cli, "trm");
    writeln!(out, "{} commands.\n", all.len())?;
    writeln!(out, "| Command | What it does |\n| :--- | :--- |")?;
    for (name, command) in &all {
        let about = command.get_about().ok_or(format!("{name} has no help"))?;
        let internal = if command.is_hide_set() {
            " *Internal: the agents call it.*"
        } else {
            ""
        };
        let anchor = name.replace(' ', "-");
        let about = sentence(about);
        writeln!(out, "| [`{name}`](#{anchor}) | {about}{internal} |")?;
    }
    if let Some(notes) = cli.get_after_help() {
        writeln!(out, "\n```text\n{notes}\n```")?;
    }
    for (name, command) in &all {
        let about = command.get_about().ok_or(format!("{name} has no help"))?;
        let usage = (*command).clone().render_usage().to_string();
        let usage = usage.trim_start_matches("Usage: ").trim();
        writeln!(
            out,
            "\n### `{name}`\n\n{}\n\n```text\n{usage}\n```",
            sentence(about)
        )?;
        let mut rows = String::new();
        for arg in arguments(command) {
            if arg.get_help().is_none() {
                return Err(format!("{name}: {} has no help", argument_name(arg)).into());
            }
            writeln!(rows, "| `{}` | {} |", argument_name(arg), describe(arg))?;
        }
        if !rows.is_empty() {
            write!(out, "\n| Argument | Meaning |\n| :--- | :--- |\n{rows}")?;
        }
    }
    Ok(out)
}

/// The commands that have a section in a reference.
fn documented(reference: &str) -> BTreeSet<&str> {
    reference
        .lines()
        .filter_map(|line| line.strip_prefix("### `")?.strip_suffix('`'))
        .collect()
}

#[test]
fn the_reference_has_every_command_as_it_is() -> TestResult {
    let path = repo_file("crates/trm-ctl/README.md");
    let readme = fs::read_to_string(&path)?;
    let (before, rest) = readme.split_once(BEGIN).ok_or("no BEGIN mark")?;
    let (current, after) = rest.split_once(END).ok_or("no END mark")?;
    let expected = format!("\n{}\n", reference(&cli())?);
    if current == expected {
        return Ok(());
    }
    if std::env::var_os("TRM_UPDATE_DOCS").is_some() {
        fs::write(&path, format!("{before}{BEGIN}{expected}{END}{after}"))?;
        return Ok(());
    }
    let (old, new) = (documented(current), documented(&expected));
    let mut report = String::from("crates/trm-ctl/README.md is out of date.\n");
    for name in new.difference(&old) {
        writeln!(report, "  added, not documented: {name}")?;
    }
    for name in old.difference(&new) {
        writeln!(report, "  removed, still documented: {name}")?;
    }
    if old == new {
        let changed = expected
            .lines()
            .find(|line| !current.lines().any(|known| known == *line));
        writeln!(report, "  changed: {}", changed.unwrap_or("(order)"))?;
    }
    write!(report, "Update it with: {UPDATE}")?;
    Err(report.into())
}

/// The code in a Markdown text: the lines of its blocks, and what is between backticks.
fn code(markdown: &str) -> Vec<&str> {
    let mut in_block = false;
    let mut found = Vec::new();
    for line in markdown.lines() {
        if line.trim_start().starts_with("```") {
            in_block = !in_block;
        } else if in_block {
            found.push(line);
        } else {
            found.extend(line.split('`').skip(1).step_by(2));
        }
    }
    found
}

/// What is wrong with the `trm` calls in a line of code: commands or options that do not exist.
fn mistakes(cli: &Command, line: &str) -> Result<Vec<String>, regex::Error> {
    // A call inside `$(…)` is checked on its own.
    let nested = Regex::new(r"\$\(([^()]*)\)")?;
    let mut calls: Vec<String> = nested
        .captures_iter(line)
        .map(|found| found[1].to_owned())
        .collect();
    calls.push(nested.replace_all(line, "X").into_owned());
    // Only where a command can start: messages of trm are quoted in the documents too.
    let call = Regex::new(r"(?:^|[;&|])\s*trm\s([^|;&]*)")?;
    let mut wrong = Vec::new();
    for text in &calls {
        for found in call.captures_iter(text) {
            let mut command = cli;
            let mut words = found[1].split_whitespace().peekable();
            while let Some(word) = words.next_if(|word| {
                command.has_subcommands() && word.starts_with(|c: char| c.is_ascii_lowercase())
            }) {
                match command.find_subcommand(word) {
                    Some(next) => command = next,
                    None => {
                        wrong.push(format!("no command {word:?} in: {line}"));
                        break;
                    }
                }
            }
            for word in words.take_while(|word| *word != "--") {
                let Some(option) = word.strip_prefix("--") else {
                    continue;
                };
                let option = option.trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
                let known = |arg: &Arg| arg.get_long() == Some(option);
                if !matches!(option, "help" | "version") && !command.get_arguments().any(known) {
                    wrong.push(format!("no option --{option} in: {line}"));
                }
            }
        }
    }
    Ok(wrong)
}

#[test]
fn hand_written_docs_only_name_what_exists() -> TestResult {
    let cli = cli();
    let mut wrong = Vec::new();
    for path in ["crates/trm-ctl/README.md", "skills/trm/SKILL.md"] {
        let text = fs::read_to_string(repo_file(path))?;
        // The rest is generated.
        let text = text.split(BEGIN).next().unwrap_or_default();
        let mut calls = 0;
        for line in code(text) {
            calls += usize::from(line.contains("trm "));
            wrong.extend(
                mistakes(&cli, line)?
                    .into_iter()
                    .map(|mistake| format!("{path}: {mistake}")),
            );
        }
        assert!(calls > 0, "{path} has no examples");
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

#[test]
fn a_call_that_no_longer_exists_is_found() -> TestResult {
    let cli = cli();
    for good in [
        "trm ls --json",
        "id=$(trm open claude - --name x)",
        "trm open claude - --cwd \"$(trm worktree add NAME)\"",
        "trm COMMAND --help",
        "trm ls | grep --count x",
        "cannot reach the trm daemon",
    ] {
        assert_eq!(mistakes(&cli, good)?, [""; 0], "{good}");
    }
    for bad in [
        "trm list",
        "trm cron pause JOB",
        "trm ls --yaml",
        "echo x | trm type PANE -",
        "trm open claude --cwd \"$(trm worktree new x)\"",
    ] {
        assert_eq!(mistakes(&cli, bad)?.len(), 1, "{bad}");
    }
    Ok(())
}
