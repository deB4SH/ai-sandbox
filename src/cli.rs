use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

#[derive(Parser, Debug)]
#[command(
    name = "ai-sandbox",
    version,
    about = "Run the pi coding agent in an ephemeral podman or docker container",
    long_about = "ai-sandbox detects the podman or docker CLI on your system and \
runs the pi-mage pi-agent sandbox as an ephemeral container: the project is mounted \
at /workspace and a fresh container is removed when the session ends."
)]
pub struct Cli {
    /// Container engine to drive the sandbox (default: auto-detect)
    #[arg(long, value_enum, value_name = "ENGINE", global = true)]
    pub engine: Option<EngineArg>,

    /// Print resolved commands instead of executing them
    #[arg(long, global = true)]
    pub dry_run: bool,

    /// Project directory (default: current directory)
    #[arg(long, value_name = "DIR", global = true)]
    pub project_dir: Option<PathBuf>,

    /// Sandbox image reference; bypasses Git scaffold selection
    /// Environment: AI_SANDBOX_IMAGE
    #[arg(long, value_name = "IMAGE", global = true)]
    pub image: Option<String>,

    /// Git repository containing sandbox scaffold flavors
    #[arg(long, global = true, value_name = "URL", conflicts_with = "image")]
    pub scaffold_repo: Option<String>,

    /// Scaffold flavor to use without interactive selection
    #[arg(long, global = true, value_name = "NAME", conflicts_with = "image")]
    pub flavor: Option<String>,

    /// List all flavors in the configured scaffold registry and exit
    #[arg(long, global = true, conflicts_with_all = ["image", "flavor"])]
    pub list_flavors: bool,

    /// Dotenv-style secrets file (KEY=VALUE) whose entries are forwarded into
    /// the container as environment variables; values are never written to disk.
    /// Relative paths resolve against the project directory.
    /// Environment: AI_SANDBOX_SECRETS_FILE
    #[arg(long, value_name = "PATH", global = true)]
    pub secrets_file: Option<PathBuf>,

    /// Comma-separated list of subdirectory names under the host ~/.pi/agent
    /// (e.g. "sessions,extensions,themes") whose sandbox counterparts
    /// /home/worker/.pi/agent/<name> are bind-mounted into the container;
    /// missing host directories are skipped silently.
    /// Also settable per project via [pi] host_mount in .ai-sandbox/config.toml;
    /// the flag wins when non-empty.
    #[arg(long, value_name = "NAMES", value_delimiter = ',', global = true)]
    pub enable_pi_host_mount: Vec<String>,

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
    /// Ensure the image exists, then start an ephemeral sandbox attached to the pi TUI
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
    /// Open an interactive shell in an ephemeral sandbox container
    Shell,
    /// Run a one-shot command in an ephemeral sandbox container
    /// (replaces the image's pi entrypoint)
    Run {
        /// Command and arguments to run inside the sandbox
        #[arg(trailing_var_arg = true, required = true)]
        cmd: Vec<String>,
    },
    /// Generate a shell completion script
    Completion {
        /// Target shell
        shell: clap_complete::Shell,
    },
}
