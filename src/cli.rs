use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

#[derive(Parser, Debug)]
#[command(
    name = "ai-sandbox",
    version,
    about = "Run the pi-mage pi-agent sandbox via podman or docker compose",
    long_about = "ai-sandbox scaffolds a .ai-sandbox/ compose stack in the current \
directory and drives the pi-mage pi-agent sandbox image with podman or docker compose."
)]
pub struct Cli {
    /// Container engine to drive the sandbox stack
    #[arg(long, value_enum, value_name = "ENGINE", global = true)]
    pub engine: Option<EngineArg>,

    /// Print resolved commands instead of executing them
    #[arg(long, global = true)]
    pub dry_run: bool,

    /// Project directory (default: current directory)
    #[arg(long, value_name = "DIR", global = true)]
    pub project_dir: Option<PathBuf>,

    /// Sandbox image reference (default: localhost/ai-sandbox:<project-slug>)
    /// Environment: AI_SANDBOX_IMAGE
    #[arg(long, value_name = "IMAGE", global = true)]
    pub image: Option<String>,

    /// Dotenv-style secrets file (KEY=VALUE) whose entries are forwarded into
    /// the container as environment variables; values are never written to disk.
    /// Relative paths resolve against the project directory.
    /// Environment: AI_SANDBOX_SECRETS_FILE
    #[arg(long, value_name = "PATH", global = true)]
    pub secrets_file: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum EngineArg {
    /// Auto-detect: prefer podman, fall back to docker
    Auto,
    /// Always use podman
    Podman,
    /// Always use docker
    Docker,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Ensure the image exists, then start the sandbox attached to the pi TUI
    Up {
        /// Force a rebuild of the sandbox image
        #[arg(long)]
        build: bool,
    },
    /// Build (or rebuild) the sandbox image
    Build {
        /// Do not use the build cache
        #[arg(long)]
        no_cache: bool,
    },
    /// Stop and remove the sandbox stack
    Down {
        /// Also remove named volumes
        #[arg(long)]
        purge: bool,
    },
    /// Open a shell in an ephemeral sandbox container
    Shell,
    /// Run a command in the running sandbox stack (non-TTY)
    Exec {
        /// Command and arguments to run inside the sandbox
        #[arg(trailing_var_arg = true, required = true)]
        cmd: Vec<String>,
    },
    /// Run a one-shot command in an ephemeral sandbox container
    Run {
        /// Command and arguments to run inside the sandbox
        #[arg(trailing_var_arg = true, required = true)]
        cmd: Vec<String>,
    },
    /// Show sandbox logs
    Logs {
        /// Follow log output
        #[arg(short, long)]
        follow: bool,
    },
    /// Generate a shell completion script
    Completion {
        /// Target shell
        shell: clap_complete::Shell,
    },
}
