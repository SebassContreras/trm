//! Asks before a command ends or deletes something.

use std::io::{IsTerminal as _, stderr, stdin};

use clap::Args;

use crate::CtlError;

#[derive(Args)]
pub struct Confirm {
    /// Do it without asking. Needed when there is no terminal to ask on.
    #[arg(long, short)]
    yes: bool,
}

impl Confirm {
    /// `consequences` is what will happen, as a sentence.
    pub fn ask(&self, consequences: &str) -> Result<(), CtlError> {
        if self.yes {
            return Ok(());
        }
        if !stdin().is_terminal() || !stderr().is_terminal() {
            return Err(CtlError::Usage(format!(
                "{consequences} Add --yes to do it."
            )));
        }
        eprint!("{consequences} Continue? [y/N] ");
        let mut answer = String::new();
        stdin()
            .read_line(&mut answer)
            .map_err(|e| CtlError::Usage(format!("cannot read the answer: {e}")))?;
        match answer.trim() {
            "y" | "Y" | "yes" => Ok(()),
            _ => Err(CtlError::Cancelled),
        }
    }
}
