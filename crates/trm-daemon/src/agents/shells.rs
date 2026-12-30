//! Tells the background shells that an agent waits for (tests, builds) from the servers it left
//! running, which never end and so would make it look busy forever.

use std::{collections::HashSet, fs, path::Path};

/// Shells that Claude Code runs its commands with.
const SHELLS: &[&str] = &["bash", "zsh", "sh", "dash"];

/// `TCP_LISTEN` as `/proc/net/tcp` spells it.
const LISTEN: &str = "0A";

/// How many of the shells that the process `agent` started run a server: something in them listens
/// on a TCP port chosen on purpose, not on one the kernel gave out, as tests tend to do.
pub(super) fn serving(agent: i32) -> usize {
    let shells: Vec<i32> = children(agent)
        .into_iter()
        .filter(|pid| {
            fs::read_to_string(format!("/proc/{pid}/comm"))
                .is_ok_and(|name| SHELLS.contains(&name.trim()))
        })
        .collect();
    if shells.is_empty() {
        return 0;
    }
    let ephemeral = fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range")
        .ok()
        .and_then(|text| parse_range(&text))
        .unwrap_or((32768, 60999));
    let listening: HashSet<String> = ["/proc/net/tcp", "/proc/net/tcp6"]
        .into_iter()
        .filter_map(|table| fs::read_to_string(table).ok())
        .flat_map(|table| server_sockets(&table, ephemeral))
        .collect();
    shells
        .into_iter()
        .filter(|&shell| any_in_tree(shell, |pid| holds_socket(pid, &listening)))
        .count()
}

/// The processes that `pid` started, from any of its threads.
fn children(pid: i32) -> Vec<i32> {
    let Ok(threads) = fs::read_dir(format!("/proc/{pid}/task")) else {
        return Vec::new();
    };
    threads
        .flatten()
        .filter_map(|thread| fs::read_to_string(thread.path().join("children")).ok())
        .flat_map(|pids| {
            pids.split_whitespace()
                .filter_map(|pid| pid.parse().ok())
                .collect::<Vec<_>>()
        })
        .collect()
}

fn any_in_tree(root: i32, test: impl Fn(i32) -> bool) -> bool {
    let mut pending = vec![root];
    while let Some(pid) = pending.pop() {
        if test(pid) {
            return true;
        }
        pending.extend(children(pid));
    }
    false
}

fn holds_socket(pid: i32, sockets: &HashSet<String>) -> bool {
    fs::read_dir(format!("/proc/{pid}/fd")).is_ok_and(|fds| {
        fds.flatten()
            .filter_map(|fd| fs::read_link(fd.path()).ok())
            .any(|target| socket_inode(&target).is_some_and(|inode| sockets.contains(inode)))
    })
}

/// The `123` of `socket:[123]`.
fn socket_inode(target: &Path) -> Option<&str> {
    target.to_str()?.strip_prefix("socket:[")?.strip_suffix(']')
}

fn parse_range(text: &str) -> Option<(u16, u16)> {
    let mut ports = text.split_whitespace().map(str::parse);
    Some((ports.next()?.ok()?, ports.next()?.ok()?))
}

/// The inodes of the sockets in a `/proc/net/tcp` table that listen on a port outside `ephemeral`.
fn server_sockets(table: &str, ephemeral: (u16, u16)) -> Vec<String> {
    table
        .lines()
        .skip(1)
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let (_, port) = fields.nth(1)?.rsplit_once(':')?;
            let port = u16::from_str_radix(port, 16).ok()?;
            if fields.nth(1)? != LISTEN || (ephemeral.0..=ephemeral.1).contains(&port) {
                return None;
            }
            fields.nth(5).map(str::to_owned)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_listening_sockets_on_a_chosen_port_are_servers() {
        // Port 3000 listening, port 40000 listening and a connection from port 3000.
        let table = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:0BB8 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 111 1 0 100 0 0 10 0
   1: 0100007F:9C40 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 222 1 0 100 0 0 10 0
   2: 0100007F:0BB8 0100007F:9C41 01 00000000:00000000 00:00000000 00000000  1000        0 333 1 0 100 0 0 10 0";
        assert_eq!(server_sockets(table, (32768, 60999)), ["111"]);
        assert_eq!(parse_range("32768\t60999\n"), Some((32768, 60999)));
        assert_eq!(socket_inode(Path::new("socket:[111]")), Some("111"));
        assert_eq!(socket_inode(Path::new("/dev/null")), None);
    }
}
