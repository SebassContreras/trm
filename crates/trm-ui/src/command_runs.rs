//! What this window knows of the commands it runs in the background.

use std::collections::HashMap;

use trm_proto::CommandRunId;

/// The last run of a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandRun {
    Running {
        /// The user has asked to end it, so its end is no news.
        stopping: bool,
    },
    Finished {
        /// `None` if it did not start or did not end by itself; `output` says why.
        exit_code: Option<i32>,
        output: String,
        /// Whether the panel shows `output`.
        shown: bool,
    },
}

/// The last run of each command, by the id of its snippet.
#[derive(Debug, Default)]
pub struct CommandRuns(HashMap<CommandRunId, CommandRun>);

impl CommandRuns {
    pub fn get(&self, id: CommandRunId) -> Option<&CommandRun> {
        self.0.get(&id)
    }

    /// Forgets the previous run. Returns `false` if that one is still going.
    pub fn start(&mut self, id: CommandRunId) -> bool {
        if matches!(self.0.get(&id), Some(CommandRun::Running { .. })) {
            return false;
        }
        self.0.insert(id, CommandRun::Running { stopping: false });
        true
    }

    pub fn stop(&mut self, id: CommandRunId) {
        if let Some(CommandRun::Running { stopping }) = self.0.get_mut(&id) {
            *stopping = true;
        }
    }

    /// Keeps the result, in sight if the command failed: nothing else would tell.
    pub fn finish(&mut self, id: CommandRunId, exit_code: Option<i32>, output: String) {
        match self.0.get(&id) {
            Some(CommandRun::Running { stopping: true }) => {
                self.0.remove(&id);
            }
            Some(CommandRun::Running { stopping: false }) => {
                let shown = exit_code != Some(0);
                self.0.insert(
                    id,
                    CommandRun::Finished {
                        exit_code,
                        output,
                        shown,
                    },
                );
            }
            Some(CommandRun::Finished { .. }) | None => {}
        }
    }

    /// The daemon only tells the connection that started a command how it ended.
    pub fn connection_lost(&mut self) {
        for run in self.0.values_mut() {
            if matches!(run, CommandRun::Running { .. }) {
                *run = CommandRun::Finished {
                    exit_code: None,
                    output: "The connection to the daemon was lost while it was running."
                        .to_owned(),
                    shown: true,
                };
            }
        }
    }

    pub fn toggle_output(&mut self, id: CommandRunId) {
        if let Some(CommandRun::Finished { shown, .. }) = self.0.get_mut(&id) {
            *shown = !*shown;
        }
    }

    /// Whether the last run ended well and nobody is reading its output, so it can be forgotten.
    pub fn is_settled(&self, id: CommandRunId) -> bool {
        matches!(
            self.0.get(&id),
            Some(CommandRun::Finished {
                exit_code: Some(0),
                shown: false,
                ..
            })
        )
    }

    pub fn forget(&mut self, id: CommandRunId) {
        self.0.remove(&id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: CommandRunId = CommandRunId(1);

    fn shown(runs: &CommandRuns) -> Option<bool> {
        match runs.get(ID)? {
            CommandRun::Finished { shown, .. } => Some(*shown),
            CommandRun::Running { .. } => None,
        }
    }

    #[test]
    fn only_a_failure_shows_its_output_by_itself() {
        let mut runs = CommandRuns::default();
        for (exit_code, expected) in [(Some(0), false), (Some(2), true), (None, true)] {
            assert!(runs.start(ID));
            assert!(!runs.start(ID), "it is already running");
            runs.finish(ID, exit_code, "out".to_owned());
            assert_eq!(shown(&runs), Some(expected));
            runs.toggle_output(ID);
            assert_eq!(shown(&runs), Some(!expected));
        }
    }

    #[test]
    fn only_a_success_with_its_output_closed_is_settled() {
        let mut runs = CommandRuns::default();
        for (exit_code, expected) in [(Some(0), true), (Some(2), false), (None, false)] {
            assert!(runs.start(ID));
            assert!(!runs.is_settled(ID), "it is still running");
            runs.finish(ID, exit_code, "out".to_owned());
            assert_eq!(runs.is_settled(ID), expected);
            runs.toggle_output(ID);
            assert!(!runs.is_settled(ID));
        }
    }

    #[test]
    fn a_run_the_user_stopped_leaves_nothing_behind() {
        let mut runs = CommandRuns::default();
        assert!(runs.start(ID));
        runs.stop(ID);
        assert!(!runs.start(ID), "it has not ended yet");
        runs.finish(ID, None, "killed by the user".to_owned());
        assert_eq!(runs.get(ID), None);
    }

    #[test]
    fn losing_the_connection_ends_the_wait() {
        let mut runs = CommandRuns::default();
        assert!(runs.start(ID));
        runs.connection_lost();
        assert_eq!(shown(&runs), Some(true));
        assert!(runs.start(ID));
    }
}
