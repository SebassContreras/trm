//! What the user is told before a tab or pane with running programs is closed.
//! Pure on purpose, so it is covered by unit tests; drawing lives in `main.rs`.

use trm_proto::{SessionId, TabId};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseTarget {
    Tab(TabId),
    Pane(SessionId),
}

/// A tab or pane the user asked to close.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Closing {
    pub target: CloseTarget,
    /// What closing it would end, once the daemon has said and if there is anything to
    /// confirm.
    pub losses: Option<String>,
}

/// `2 terminals, claude and node ×3`. `None` if only idle shells would end, which needs no
/// confirmation.
pub fn losses(terminals: u32, processes: &[String]) -> Option<String> {
    if processes.is_empty() {
        return None;
    }
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for name in processes {
        match counts.iter_mut().find(|(seen, _)| seen == name) {
            Some((_, count)) => *count += 1,
            None => counts.push((name, 1)),
        }
    }
    let mut parts = vec![match terminals {
        1 => "1 terminal".to_owned(),
        n => format!("{n} terminals"),
    }];
    parts.extend(counts.into_iter().map(|(name, count)| {
        if count == 1 {
            name.to_owned()
        } else {
            format!("{name} ×{count}")
        }
    }));
    let last = parts.pop()?;
    Some(format!("{} and {last}", parts.join(", ")))
}

/// `1 process could not be ended: sudo (42)`.
pub fn survivors(processes: &[(u32, String)]) -> String {
    let list: Vec<String> = processes
        .iter()
        .map(|(pid, name)| format!("{name} ({pid})"))
        .collect();
    let subject = match processes.len() {
        1 => "1 process".to_owned(),
        n => format!("{n} processes"),
    };
    format!("{subject} could not be ended: {}", list.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn idle_shells_need_no_confirmation() {
        assert_eq!(losses(3, &[]), None);
    }

    #[test]
    fn everything_that_would_end_is_named_once_with_its_count() {
        assert_eq!(
            losses(1, &names(&["claude"])).as_deref(),
            Some("1 terminal and claude")
        );
        assert_eq!(
            losses(2, &names(&["node", "claude", "node", "node"])).as_deref(),
            Some("2 terminals, node ×3 and claude")
        );
    }

    #[test]
    fn survivors_are_named_with_their_pid() {
        assert_eq!(
            survivors(&[(42, "sudo".to_owned())]),
            "1 process could not be ended: sudo (42)"
        );
        assert_eq!(
            survivors(&[(42, "sudo".to_owned()), (43, "top".to_owned())]),
            "2 processes could not be ended: sudo (42), top (43)"
        );
    }
}
