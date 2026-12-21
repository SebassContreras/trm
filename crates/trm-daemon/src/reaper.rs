//! Finds and ends every process a pane started.
//!
//! Process groups are not enough: a background job has its own group, and some programs
//! (Claude Code runs its tools this way) start children in a new session. Each start of a pane
//! therefore puts a unique token in the shell's environment, which every descendant inherits,
//! and `/proc` is searched for it. Processes of the shell's own terminal session count too,
//! even if they cleared their environment.
//!
//! Limit: a process that cleared its environment *and* left the session is not found.

use std::{
    collections::HashSet,
    fs, io, thread,
    time::{Duration, Instant},
};

use rustix::{
    io::Errno,
    process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal},
};

/// The environment variable that marks the processes of one start of a pane.
pub const TOKEN_VAR: &str = "TRM_SESSION_TOKEN";

/// How long processes may take to end after SIGHUP before they are killed.
const GRACE: Duration = Duration::from_millis(1500);

/// How long to keep killing before the rest is reported as survivors.
const KILL_LIMIT: Duration = Duration::from_secs(3);

const POLL: Duration = Duration::from_millis(50);

/// A token no other pane start has.
pub fn new_token() -> io::Result<String> {
    Ok(fs::read_to_string("/proc/sys/kernel/random/uuid")?
        .trim()
        .to_owned())
}

/// Recognizes the processes of one start of a pane.
#[derive(Debug, Clone)]
pub struct Marker {
    /// The `TOKEN_VAR=token` entry as it appears in `/proc/<pid>/environ`.
    entry: Vec<u8>,
    /// The pane's shell, which leads its terminal session.
    leader: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    pub name: String,
}

impl Marker {
    pub fn new(token: &str, leader: u32) -> Self {
        Self {
            entry: format!("{TOKEN_VAR}={token}").into_bytes(),
            leader,
        }
    }

    pub fn leader(&self) -> u32 {
        self.leader
    }

    /// The process `pid` if it belongs to the pane and has not ended. A process that vanishes
    /// or belongs to another user is simply not ours.
    fn check(&self, pid: u32) -> Option<Process> {
        let stat = Stat::parse(&fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)?;
        if stat.ended {
            return None;
        }
        let ours = stat.session == self.leader
            || fs::read(format!("/proc/{pid}/environ"))
                .is_ok_and(|environ| environ.split(|b| *b == 0).any(|e| e == self.entry));
        ours.then_some(Process {
            pid,
            name: stat.name,
        })
    }
}

/// Every live process that belongs to one of `markers`.
pub fn find(markers: &[Marker]) -> io::Result<Vec<Process>> {
    let own = std::process::id();
    let mut found = Vec::new();
    for entry in fs::read_dir("/proc")? {
        let Some(pid) = entry?.file_name().to_str().and_then(|n| n.parse().ok()) else {
            continue;
        };
        if pid != own
            && let Some(process) = markers.iter().find_map(|marker| marker.check(pid))
        {
            found.push(process);
        }
    }
    Ok(found)
}

/// Ends every process of `markers`: SIGHUP, a grace period, then SIGKILL until a search finds
/// none. Returns the processes that are still alive at the end.
pub fn terminate(markers: &[Marker]) -> io::Result<Vec<Process>> {
    terminate_with_grace(markers, GRACE)
}

/// Immediately sends SIGKILL to every process of `markers` without a SIGHUP grace period.
pub fn terminate_now(markers: &[Marker]) -> io::Result<Vec<Process>> {
    terminate_with_grace(markers, Duration::ZERO)
}

fn terminate_with_grace(markers: &[Marker], grace: Duration) -> io::Result<Vec<Process>> {
    let started = Instant::now();
    let mut asked = HashSet::new();
    loop {
        let found = find(markers)?;
        let elapsed = started.elapsed();
        if found.is_empty() || elapsed > grace + KILL_LIMIT {
            return Ok(found);
        }
        for process in &found {
            if elapsed >= grace {
                signal(markers, process.pid, Signal::KILL);
            } else if asked.insert(process.pid) {
                signal(markers, process.pid, Signal::HUP);
                // A stopped process would not handle the SIGHUP.
                signal(markers, process.pid, Signal::CONT);
            }
        }
        thread::sleep(POLL);
    }
}

/// Signals `pid` if it still is a process of the pane. The pidfd pins the process, so the
/// signal cannot reach another one that got the same pid in the meantime.
fn signal(markers: &[Marker], pid: u32, signal: Signal) {
    let Some(target) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
        return;
    };
    let sent = pidfd_open(target, PidfdFlags::empty()).and_then(|pidfd| {
        if markers.iter().any(|marker| marker.check(pid).is_some()) {
            pidfd_send_signal(&pidfd, signal)
        } else {
            Ok(())
        }
    });
    match sent {
        // Not permitted (a `sudo` child): it stays alive and `terminate` reports it.
        Ok(()) | Err(Errno::SRCH | Errno::PERM) => {}
        Err(e) => eprintln!("trm-daemon: cannot signal process {pid}: {e}"),
    }
}

/// The fields of `/proc/<pid>/stat` needed here.
#[derive(Debug, PartialEq, Eq)]
struct Stat {
    name: String,
    /// Already dead, only waiting for its parent to collect it.
    ended: bool,
    session: u32,
}

impl Stat {
    /// The name is in parentheses and may itself contain spaces and parentheses.
    fn parse(text: &str) -> Option<Self> {
        let (head, tail) = text.rsplit_once(')')?;
        let name = head.split_once('(')?.1.to_owned();
        let mut fields = tail.split_whitespace();
        let ended = matches!(fields.next()?, "Z" | "X");
        // After the state come the parent, the process group and the session.
        let session = fields.nth(2)?.parse().ok()?;
        Some(Self {
            name,
            ended,
            session,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_lines_are_read_whatever_the_process_is_called() {
        let stat = |text| Stat::parse(text).map(|s| (s.name, s.ended, s.session));
        assert_eq!(
            stat("42 (bash) S 1 42 40 34816 42 4194560"),
            Some(("bash".to_owned(), false, 40))
        );
        assert_eq!(
            stat("42 (a) Z (b) R 1 42 41 0"),
            Some(("a) Z (b".to_owned(), false, 41))
        );
        assert_eq!(
            stat("42 (gone) Z 1 42 40 0"),
            Some(("gone".to_owned(), true, 40))
        );
        assert_eq!(stat("garbage"), None);
    }

    #[test]
    fn tokens_are_unique() -> io::Result<()> {
        assert_ne!(new_token()?, new_token()?);
        Ok(())
    }
}
