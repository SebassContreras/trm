//! Answers the questions of `ssh.exe`, which has no terminal to ask in.
//!
//! OpenSSH runs the program named by `SSH_ASKPASS` with the question as its argument and reads the
//! answer from its stdout. That program is `trm-ui` itself: `main` calls [`answer_ssh`] before it
//! opens any window. The password travels in the environment of that one `ssh.exe`, never in a
//! command line or a file.

use std::{env, io, process::Command};

const ENABLED_VAR: &str = "TRM_ASKPASS";
const PASSWORD_VAR: &str = "TRM_ASKPASS_PASSWORD";
const TRUSTED_KEY_VAR: &str = "TRM_ASKPASS_TRUSTED_KEY";
/// Starts the line of stderr that tells the UI which host key nobody has accepted yet.
const UNKNOWN_KEY_MARK: &str = "trm-unknown-host-key: ";

/// What `ssh.exe` may be told during one connection.
#[derive(Clone, Default)]
pub struct Answers {
    pub password: Option<String>,
    /// Fingerprint of the host key the user has just accepted.
    pub trusted_key: Option<String>,
}

impl Answers {
    /// Makes `command` (an `ssh.exe`) ask this program instead of a terminal.
    pub fn attach(&self, command: &mut Command) -> io::Result<()> {
        command
            .env("SSH_ASKPASS", env::current_exe()?)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env(ENABLED_VAR, "1");
        for (name, value) in [
            (PASSWORD_VAR, &self.password),
            (TRUSTED_KEY_VAR, &self.trusted_key),
        ] {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        Ok(())
    }
}

/// If `ssh.exe` started this process to ask something, answers it and returns the exit code.
pub fn answer_ssh() -> Option<i32> {
    env::var_os(ENABLED_VAR)?;
    let question = env::args().nth(1).unwrap_or_default();
    let password = env::var(PASSWORD_VAR).ok();
    let trusted_key = env::var(TRUSTED_KEY_VAR).ok();
    match answer(&question, password.as_deref(), trusted_key.as_deref()) {
        Ok(answer) => {
            println!("{answer}");
            Some(0)
        }
        Err(Refusal::UnknownKey(key)) => {
            eprintln!("{UNKNOWN_KEY_MARK}{key}");
            Some(1)
        }
        Err(Refusal::NothingToSay) => Some(1),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Refusal {
    UnknownKey(String),
    NothingToSay,
}

fn answer(
    question: &str,
    password: Option<&str>,
    trusted_key: Option<&str>,
) -> Result<String, Refusal> {
    if let Some(key) = fingerprint(question) {
        // `ssh` takes the fingerprint itself as a yes, and only if it is the one it got.
        return if trusted_key == Some(key) {
            Ok(key.to_owned())
        } else {
            Err(Refusal::UnknownKey(key.to_owned()))
        };
    }
    // Any other yes or no question must not get the password as its answer.
    if question.contains("(yes/no")
        || question.contains("type 'yes'")
        || question.starts_with("Enter passphrase")
    {
        return Err(Refusal::NothingToSay);
    }
    password.map(str::to_owned).ok_or(Refusal::NothingToSay)
}

fn fingerprint(question: &str) -> Option<&str> {
    question
        .split_whitespace()
        .find(|word| word.starts_with("SHA256:"))
        .map(|word| word.trim_end_matches('.'))
}

/// The host key that was refused for being unknown, from the stderr of `ssh.exe`.
pub fn unknown_key(stderr: &str) -> Option<String> {
    stderr
        .lines()
        .rev()
        .find_map(|line| line.trim().strip_prefix(UNKNOWN_KEY_MARK))
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST_KEY: &str = "The authenticity of host '192.168.0.53 (192.168.0.53)' can't be \
        established.\nED25519 key fingerprint is SHA256:abc/D+f.\nThis key is not known by any \
        other names.\nAre you sure you want to continue connecting (yes/no/[fingerprint])? ";

    #[test]
    fn the_password_only_answers_a_question_about_it() {
        let ask = |question| answer(question, Some("s3cret"), None);
        assert_eq!(
            ask("ana@192.168.0.53's password: "),
            Ok("s3cret".to_owned())
        );
        assert_eq!(ask("yesenia@pc's password: "), Ok("s3cret".to_owned()));
        assert_eq!(
            ask("(ana@192.168.0.53) Password: "),
            Ok("s3cret".to_owned())
        );
        assert_eq!(
            ask("Please type 'yes', 'no' or the fingerprint: "),
            Err(Refusal::NothingToSay)
        );
        assert_eq!(
            ask("Enter passphrase for key 'C:\\Users\\ana/.ssh/id_ed25519': "),
            Err(Refusal::NothingToSay)
        );
        assert_eq!(
            answer("ana@host's password: ", None, None),
            Err(Refusal::NothingToSay)
        );
    }

    #[test]
    fn a_host_key_is_accepted_only_if_it_is_the_one_the_user_saw() {
        let key = "SHA256:abc/D+f";
        let refused = Err(Refusal::UnknownKey(key.to_owned()));
        assert_eq!(answer(HOST_KEY, Some("s3cret"), None), refused);
        assert_eq!(answer(HOST_KEY, None, Some("SHA256:other")), refused);
        assert_eq!(answer(HOST_KEY, None, Some(key)), Ok(key.to_owned()));
    }

    #[test]
    fn the_unknown_key_is_found_in_the_stderr_of_ssh() {
        let stderr =
            format!("warning\r\n{UNKNOWN_KEY_MARK}SHA256:abc\r\nHost key verification failed.");
        assert_eq!(unknown_key(&stderr).as_deref(), Some("SHA256:abc"));
        assert_eq!(unknown_key("Host key verification failed."), None);
    }
}
