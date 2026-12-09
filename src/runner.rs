use std::path::{Path, PathBuf};
use std::process::Command as ProcessCommand;

use anyhow::{Context, Result, bail};
use clap::Parser;

use crate::cli::{Cli, Command, EngineArg};
use crate::{completions, config, engine, scaffold, secrets};

/// Parse the CLI and dispatch to the requested subcommand.
pub fn run() -> Result<()> {
    let cli = Cli::parse();

    // Completion needs no project dir or engine: short-circuit.
    if let Some(Command::Completion { shell }) = cli.command {
        return completions::generate(shell);
    }

    let project_dir = match cli.project_dir {
        Some(dir) => dir,
        None => std::env::current_dir().context("could not determine current directory")?,
    };
    let project_dir = project_dir
        .canonicalize()
        .with_context(|| format!("project directory {} does not exist", project_dir.display()))?;

    let cfg = config::Config::load(&project_dir)?;
    let engine_arg = cli.engine.or(cfg.engine).unwrap_or(EngineArg::Auto);
    let path_env = std::env::var("PATH").unwrap_or_default();

    // 1. Engine detection: find the podman or docker CLI on PATH, record what
    //    was found (path + version), and log it to the console. Everything
    //    else is driven through this CLI directly — no compose backend.
    let resolved = engine::resolve(engine_arg, &path_env)?;
    println!(
        "ai-sandbox: engine: {} ({}) — {}",
        resolved.engine.binary(),
        resolved.engine_path.display(),
        resolved
            .engine_version
            .as_deref()
            .unwrap_or("version unknown"),
    );

    // Secrets file: parsed up front so a bad path or malformed line fails
    // fast, before any scaffold is written. Flag wins over the env var.
    let secrets_source = match (
        &cli.secrets_file,
        std::env::var_os("AI_SANDBOX_SECRETS_FILE"),
    ) {
        (Some(path), _) => Some(path.clone()),
        (None, Some(path)) => Some(PathBuf::from(path)),
        (None, None) => None,
    };
    let secrets = match &secrets_source {
        Some(path) => {
            let path = if path.is_relative() {
                project_dir.join(path)
            } else {
                path.clone()
            };
            secrets::load(&path)?
        }
        None => Vec::new(),
    };

    let slug = scaffold::slug(&project_dir);
    let report = scaffold::ensure(&project_dir)?;
    for path in &report.created {
        eprintln!("ai-sandbox: created {}", path.display());
    }

    let (image, custom_image) = resolve_image(cli.image.as_deref(), &slug);
    // Rootless podman maps only container uid 0 to the host user, so the
    // container must run as uid/gid 0 there; elsewhere use the host uid/gid.
    // A user-exported SANDBOX_UID/SANDBOX_GID pair always overrides that.
    let (sandbox_uid, sandbox_gid) = match user_uid_gid_override() {
        Some(pair) => pair,
        None => sandbox_uid_gid(engine::rootless_podman(&resolved, &path_env)),
    };
    let ctx = Ctx {
        resolved,
        project_dir,
        config: cfg,
        dry_run: cli.dry_run,
        image,
        custom_image,
        sandbox_uid,
        sandbox_gid,
        secrets,
    };
    ctx.dispatch(cli.command.unwrap_or(Command::Up { build: false }))
}

/// Default uid/gid for the sandbox container.
///
/// Rootless podman: container uid 0 is the only uid mapped to the host user,
/// so run as 0 (namespaced root, not real root). Otherwise: the host uid/gid,
/// so bind-mounted files stay user-owned. A user-exported SANDBOX_UID /
/// SANDBOX_GID always wins (see `user`).
fn sandbox_uid_gid(rootless_podman: bool) -> (String, String) {
    if rootless_podman {
        return ("0".to_string(), "0".to_string());
    }
    let uid = unsafe { libc::getuid() };
    let gid = unsafe { libc::getgid() };
    (uid.to_string(), gid.to_string())
}

/// A user-exported SANDBOX_UID/SANDBOX_GID pair (both must be set and
/// non-empty) overrides the automatic uid/gid choice — the documented
/// escape hatch for bind-mount ownership issues.
fn user_uid_gid_override() -> Option<(String, String)> {
    let uid = std::env::var("SANDBOX_UID")
        .ok()
        .filter(|s| !s.trim().is_empty())?;
    let gid = std::env::var("SANDBOX_GID")
        .ok()
        .filter(|s| !s.trim().is_empty())?;
    Some((uid, gid))
}

/// Resolve the effective sandbox image: `--image` flag, then the
/// `AI_SANDBOX_IMAGE` env var, then the local default. The bool reports
/// whether the reference came from the user.
fn resolve_image(cli_image: Option<&str>, slug: &str) -> (String, bool) {
    let env_image = std::env::var("AI_SANDBOX_IMAGE").ok();
    resolve_image_with(cli_image, env_image.as_deref(), slug)
}

/// Pure precedence logic, split out for parallel-safe unit testing.
fn resolve_image_with(
    cli_image: Option<&str>,
    env_image: Option<&str>,
    slug: &str,
) -> (String, bool) {
    if let Some(img) = cli_image.map(str::trim).filter(|s| !s.is_empty()) {
        return (img.to_string(), true);
    }
    if let Some(img) = env_image.map(str::trim).filter(|s| !s.is_empty()) {
        return (img.to_string(), true);
    }
    (format!("localhost/ai-sandbox:{slug}"), false)
}

struct Ctx {
    resolved: engine::Resolved,
    project_dir: PathBuf,
    config: config::Config,
    dry_run: bool,
    /// Effective sandbox image reference.
    image: String,
    /// Whether the reference came from the user (--image or AI_SANDBOX_IMAGE),
    /// in which case `up` pulls it when missing instead of building.
    custom_image: bool,
    /// uid/gid for the container's `--user` flag.
    sandbox_uid: String,
    sandbox_gid: String,
    /// Entries from --secrets-file / AI_SANDBOX_SECRETS_FILE, forwarded into
    /// the container regardless of the allowlist (the file is the grant).
    secrets: Vec<secrets::Secret>,
}

impl Ctx {
    /// Run a command, or print it (shell-quoted) under --dry-run.
    ///
    /// Secrets-file entries ride along as real environment variables of the
    /// engine child process; the `run -e NAME` name-only form then resolves
    /// them from that environment. Values never touch argv or disk.
    fn exec(&self, argv: &[String]) -> Result<()> {
        if self.dry_run {
            println!("{}", shell_join(argv));
            return Ok(());
        }
        let mut cmd = ProcessCommand::new(&argv[0]);
        cmd.args(&argv[1..]);
        for secret in &self.secrets {
            cmd.env(&secret.name, &secret.value);
        }
        let status = cmd
            .status()
            .with_context(|| format!("failed to run {}", shell_join(argv)))?;
        if !status.success() {
            bail!("command failed with {status}: {}", shell_join(argv));
        }
        Ok(())
    }

    /// Environment variable names to forward into the container: allowlisted
    /// variables set in the host environment, plus secrets-file entries
    /// (deduped — the file is the more specific source and wins on collision
    /// via the child process environment).
    fn forwarded_env(&self) -> Vec<String> {
        let mut names: Vec<String> = std::env::vars_os()
            .filter_map(|(k, _)| k.into_string().ok())
            .filter(|name| self.config.env_allowed(name))
            .collect();
        for secret in &self.secrets {
            if !names.contains(&secret.name) {
                names.push(secret.name.clone());
            }
        }
        names
    }

    fn ensure_pi_dir(&self) -> Result<()> {
        if self.dry_run {
            return Ok(());
        }
        if let Some(home) = std::env::var_os("HOME") {
            let pi = Path::new(&home).join(".pi");
            std::fs::create_dir_all(&pi)
                .with_context(|| format!("failed to create {}", pi.display()))?;
        }
        Ok(())
    }

    /// Build the `engine run --rm` argv for the sandbox container.
    ///
    /// The container is ephemeral: `--rm` removes it as soon as the session
    /// ends. `entrypoint` overrides the image's pi entrypoint (used by
    /// `shell` and `run`); `cmd` are the container command arguments.
    fn run_argv(&self, interactive: bool, entrypoint: Option<&str>, cmd: &[String]) -> Vec<String> {
        if self.dry_run {
            let names = self.forwarded_env();
            if !names.is_empty() {
                eprintln!(
                    "ai-sandbox: will forward env vars: {}",
                    names.join(", ")
                );
            }
        }
        let mut argv = vec![
            self.resolved.engine.binary().to_string(),
            "run".to_string(),
            "--rm".to_string(),
        ];
        if interactive {
            argv.push("-it".to_string());
        }
        // Run so bind-mounted files stay writable: uid 0 under rootless
        // podman (auto-detected), host uid/gid elsewhere.
        argv.push("--user".to_string());
        argv.push(format!("{}:{}", self.sandbox_uid, self.sandbox_gid));
        // The project at /workspace, and persistent pi config at ~/.pi.
        argv.push("-v".to_string());
        argv.push(format!("{}:/workspace:z", self.project_dir.display()));
        match std::env::var_os("HOME") {
            Some(home) => {
                argv.push("-v".to_string());
                argv.push(format!(
                    "{}:/home/worker/.pi:z",
                    Path::new(&home).join(".pi").display()
                ));
            }
            None => eprintln!(
                "ai-sandbox: warning: HOME is not set — ~/.pi will not be mounted \
                 into the sandbox"
            ),
        }
        argv.push("-w".to_string());
        argv.push("/workspace".to_string());
        // Stable HOME even when the uid is overridden; npm cache kept out of
        // the image's uid-1001-owned ~/.npm. TERM is passed explicitly —
        // TUIs like pi need it inside the container.
        argv.push("-e".to_string());
        argv.push("HOME=/home/worker".to_string());
        argv.push("-e".to_string());
        argv.push("NPM_CONFIG_CACHE=/tmp/npm".to_string());
        let term = std::env::var("TERM").unwrap_or_else(|_| "xterm-256color".to_string());
        argv.push("-e".to_string());
        argv.push(format!("TERM={term}"));
        // Name-only `-e NAME` entries: the engine resolves them from the
        // child environment (host env passthrough + injected secrets).
        for name in self.forwarded_env() {
            argv.push("-e".to_string());
            argv.push(name);
        }
        if let Some(ep) = entrypoint {
            argv.push("--entrypoint".to_string());
            argv.push(ep.to_string());
        }
        argv.push(self.image.clone());
        argv.extend(cmd.iter().cloned());
        argv
    }

    /// `engine build` argv for the sandbox image: the scaffolded Dockerfile,
    /// built from the `.ai-sandbox/` context.
    fn build_argv(&self, no_cache: bool) -> Vec<String> {
        let mut argv = vec![
            self.resolved.engine.binary().to_string(),
            "build".to_string(),
        ];
        if no_cache {
            argv.push("--no-cache".to_string());
        }
        argv.push("-t".to_string());
        argv.push(self.image.clone());
        argv.push("-f".to_string());
        argv.push(format!("{}/Dockerfile", scaffold::SANDBOX_DIR));
        argv.push(scaffold::SANDBOX_DIR.to_string());
        argv
    }

    fn dispatch(self, command: Command) -> Result<()> {
        match command {
            Command::Up { build } => self.up(build),
            Command::Build { no_cache } => self.build(no_cache),
            Command::Shell => self.shell(),
            Command::Run { cmd } => self.run_one_shot(&cmd),
            Command::Completion { .. } => {
                unreachable!("completion is handled before dispatch")
            }
        }
    }

    /// Ensure the image exists, then start an ephemeral container attached to
    /// the pi TUI. The container is removed when the session ends.
    fn up(&self, force_build: bool) -> Result<()> {
        self.ensure_image(force_build)?;
        self.exec(&self.run_argv(true, None, &[]))
    }

    /// Build or pull as needed so the sandbox image is available locally.
    fn ensure_image(&self, force_build: bool) -> Result<()> {
        self.ensure_pi_dir()?;
        let path_env = std::env::var("PATH").unwrap_or_default();
        let exists = engine::image_exists(&self.resolved, &self.image, &path_env);
        if force_build || (!self.custom_image && !exists) {
            self.exec(&self.build_argv(false))?;
        } else if self.custom_image && !exists {
            // Registry/prebuilt image not present locally: pull instead of build.
            let argv = [
                self.resolved.engine.binary().to_string(),
                "pull".to_string(),
                self.image.clone(),
            ];
            self.exec(&argv)?;
        } else if self.dry_run {
            eprintln!(
                "ai-sandbox: image {} available; skipping build/pull",
                self.image
            );
        }
        Ok(())
    }

    fn build(&self, no_cache: bool) -> Result<()> {
        self.exec(&self.build_argv(no_cache))
    }

    /// Drop into an interactive shell in an ephemeral container: same mounts
    /// and environment as `up`, but the pi entrypoint is replaced with bash.
    fn shell(&self) -> Result<()> {
        self.ensure_image(false)?;
        self.exec(&self.run_argv(true, Some("bash"), &[]))
    }

    /// Run a one-shot command in an ephemeral container. The command replaces
    /// the image's pi entrypoint, so `run -- ls` runs `ls`, not `pi ls`.
    fn run_one_shot(&self, cmd: &[String]) -> Result<()> {
        let cmd = strip_separator(cmd);
        if cmd.is_empty() {
            bail!("run requires a command");
        }
        self.ensure_image(false)?;
        let (entrypoint, args) = cmd.split_first().expect("non-empty");
        self.exec(&self.run_argv(false, Some(entrypoint), args))
    }
}

/// Drop a leading `--` separator so `run -- cmd` and `run cmd` behave alike.
fn strip_separator(cmd: &[String]) -> &[String] {
    if cmd.first().map(|s| s.as_str()) == Some("--") {
        &cmd[1..]
    } else {
        cmd
    }
}

/// Join argv into a shell-quoted, human-readable command line.
fn shell_join(argv: &[String]) -> String {
    argv.iter()
        .map(|arg| {
            if arg
                .chars()
                .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '$' | '\\' | '*' | '?' | '['))
            {
                format!("'{}'", arg.replace('\'', "'\\''"))
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_join_quotes_when_needed() {
        let argv = vec![
            "podman".to_string(),
            "run".to_string(),
            "--rm".to_string(),
            "-it".to_string(),
        ];
        assert_eq!(shell_join(&argv), "podman run --rm -it");
        let quoted = vec!["a b".to_string(), "it's".to_string()];
        assert_eq!(shell_join(&quoted), "'a b' 'it'\\''s'");
    }

    #[test]
    fn strip_separator_only_leading() {
        let with = vec!["--".to_string(), "echo".to_string()];
        assert_eq!(strip_separator(&with), &vec!["echo".to_string()][..]);
        let without = vec!["echo".to_string(), "--flag".to_string()];
        assert_eq!(strip_separator(&without), without.as_slice());
    }

    #[test]
    fn image_precedence_flag_over_env_over_default() {
        // Flag wins over env.
        assert_eq!(
            resolve_image_with(
                Some("flag.example/img:1"),
                Some("env.example/img:2"),
                "proj"
            ),
            ("flag.example/img:1".to_string(), true)
        );
        // Env wins over default.
        assert_eq!(
            resolve_image_with(None, Some("env.example/img:2"), "proj"),
            ("env.example/img:2".to_string(), true)
        );
        // Neither: local default, not custom.
        assert_eq!(
            resolve_image_with(None, None, "proj"),
            ("localhost/ai-sandbox:proj".to_string(), false)
        );
        // Blank values are treated as unset.
        assert_eq!(
            resolve_image_with(Some("  "), Some(""), "proj"),
            ("localhost/ai-sandbox:proj".to_string(), false)
        );
        // Surrounding whitespace is trimmed.
        assert_eq!(
            resolve_image_with(
                Some(" rm.macslabs.de/containerimages/pi-mage:0.1.3 "),
                None,
                "proj"
            ),
            (
                "rm.macslabs.de/containerimages/pi-mage:0.1.3".to_string(),
                true
            )
        );
    }

    #[test]
    fn sandbox_uid_gid_defaults() {
        // Rootless podman: only container uid 0 maps to the host user.
        assert_eq!(sandbox_uid_gid(true), ("0".to_string(), "0".to_string()));
        // Otherwise: the host uid/gid.
        let uid = unsafe { libc::getuid() }.to_string();
        let gid = unsafe { libc::getgid() }.to_string();
        assert_eq!(sandbox_uid_gid(false), (uid, gid));
    }
}