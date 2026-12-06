use std::io::{self, Write};

use anyhow::Result;
use clap::CommandFactory;

use crate::cli::Cli;

/// Emit a completion script for `shell` on stdout.
pub fn generate(shell: clap_complete::Shell) -> Result<()> {
    let mut cmd = Cli::command();
    let name = cmd.get_name().to_string();
    clap_complete::generate(shell, &mut cmd, &name, &mut io::stdout());
    io::stdout().flush()?;
    Ok(())
}
