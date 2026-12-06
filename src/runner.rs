use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command as ProcessCommand;

use anyhow::{Context, Result, bail};
use clap::Parser;

use crate::cli::{Cli, Command, EngineArg};
use crate::{completions, config, engine, scaffold, secrets};

/// Parse the CLI and dispatch to the requested subcommand.
pub fn run() -> Result<()> {
    let cli = Cli::parse();

    // Completion needs no project dir, engine, or scaffold: short-circuit.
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
    let resolved = engine::resolve(engine_arg, &path_env)?;
    // Fail fast with actionable guidance on broken engine/compose setups
    // (e.g. DOCKER_HOST pointing at a podman socket that was never enabled).
    engine::preflight(&resolved, &path_env, cli.dry_run)?;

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
    let report = scaffold::ensure(&project_dir, &slug)?;
    for path in &report.created {
        eprintln!("ai-sandbox: created {}", path.display());
    }

    let (image, custom_image) = resolve_image(cli.image.as_deref(), &slug);
    // Rootless podman maps only container uid 0 to the host user, so the
    // container must run as uid/gid 0 there; elsewhere use the host uid/gid.
    // Skipped under --dry-run: the uid only affects the compose child env,
    // never the printed command.
    let (sandbox_uid, sandbox_gid) = if cli.dry_run {
        (String::new(), String::new())
    } else {
        sandbox_uid_gid(engine::rootless_podman(&resolved, &path_env))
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
/// SANDBOX_GID always wins (see exec).
fn sandbox_uid_gid(rootless_podman: bool) -> (String, String) {
    if rootless_podman {
        return ("0".to_string(), "0".to_string());
    }
    let uid = unsafe { libc::getuid() };
    let gid = unsafe { libc::getgid() };
    (uid.to_string(), gid.to_string())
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
    /// Default uid/gid for the container (empty under --dry-run).
    sandbox_uid: String,
    sandbox_gid: String,
    /// Entries from --secrets-file / AI_SANDBOX_SECRETS_FILE, forwarded into
    /// the container regardless of the allowlist (the file is the grant).
    secrets: Vec<secrets::Secret>,
}

impl Ctx {
    fn compose_cmd(&self, extra_files: &[&Path]) -> Vec<String> {
        // Project/container naming comes from the compose file's `name:` and
        // explicit `container_name:`, so no --project-name flag is needed;
        // this keeps the argv compatible with every compose backend.
        let mut argv = self.resolved.compose.clone();
        argv.push("-f".to_string());
        argv.push(".ai-sandbox/compose.yaml".to_string());
        for file in extra_files {
            argv.push("-f".to_string());
            argv.push(file.to_string_lossy().into_owned());
        }
        argv
    }

    /// Run a command, or print it (shell-quoted) under --dry-run.
    fn exec(&self, argv: &[String]) -> Result<()> {
        if self.dry_run {
            println!("{}", shell_join(argv));
            return Ok(());
        }
        let mut cmd = ProcessCommand::new(&argv[0]);
        cmd.args(&argv[1..]);
        // Secrets-file entries ride along as real environment variables for
        // the compose child, where the override file's ${KEY:-} interpolation
        // resolves them into the container. Values never touch disk. The CLI's
        // reserved variables (SANDBOX_*, AI_SANDBOX_*) are injected after, so
        // they keep ownership of their own names.
        for secret in &self.secrets {
            cmd.env(&secret.name, &secret.value);
        }
        // A user-exported SANDBOX_UID/SANDBOX_GID always wins; otherwise
        // inject the computed default (uid 0 under rootless podman, host
        // uid/gid elsewhere) so compose interpolation resolves it.
        if std::env::var_os("SANDBOX_UID").is_none() && !self.sandbox_uid.is_empty() {
            cmd.env("SANDBOX_UID", &self.sandbox_uid);
        }
        if std::env::var_os("SANDBOX_GID").is_none() && !self.sandbox_gid.is_empty() {
            cmd.env("SANDBOX_GID", &self.sandbox_gid);
        }
        // The scaffolded compose interpolates ${AI_SANDBOX_IMAGE:-<default>};
        // surface a user-supplied image to compose through the environment.
        if self.custom_image {
            cmd.env("AI_SANDBOX_IMAGE", &self.image);
        }
        let status = cmd
            .status()
            .with_context(|| format!("failed to run {}", shell_join(argv)))?;
        if !status.success() {
            bail!("command failed with {status}: {}", shell_join(argv));
        }
        Ok(())
    }

    /// Build the runtime env-override compose file for allowlisted variables
    /// that are set in the host environment. Secret values are never written
    /// to disk: the override only carries `${VAR:-}` interpolations that
    /// compose resolves from the runner's inherited environment.
    fn env_override(&self) -> Result<Option<PathBuf>> {
        let mut names: Vec<String> = std::env::vars_os()
            .filter_map(|(k, _)| k.into_string().ok())
            .filter(|name| self.config.env_allowed(name))
            .collect();
        // Secrets-file entries are always forwarded — the file itself is the
        // explicit grant, so the allowlist does not apply. On a name collision
        // with a host environment variable the file's value wins (it is the
        // more specific, user-chosen source); dedupe keeps the override YAML
        // free of duplicate keys.
        for secret in &self.secrets {
            if !names.contains(&secret.name) {
                names.push(secret.name.clone());
            }
        }
        if names.is_empty() {
            return Ok(None);
        }
        if self.dry_run {
            eprintln!("ai-sandbox: would forward env vars: {}", names.join(", "));
            return Ok(None);
        }
        let mut yaml = String::from("services:\n  sandbox:\n    environment:\n");
        for name in &names {
            yaml.push_str(&format!("      {name}: ${{{name}:-}}\n"));
        }
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "ai-sandbox-{}-{nanos}-env.yaml",
            std::process::id()
        ));
        fs::write(&path, yaml).with_context(|| format!("failed to write {}", path.display()))?;
        Ok(Some(path))
    }

    fn compose_with_env(&self) -> Result<Vec<String>> {
        match self.env_override()? {
            Some(path) => Ok(self.compose_cmd(&[path.as_path()])),
            None => Ok(self.compose_cmd(&[])),
        }
    }

    fn ensure_pi_dir(&self) -> Result<()> {
        if self.dry_run {
            return Ok(());
        }
        if let Some(home) = std::env::var_os("HOME") {
            let pi = Path::new(&home).join(".pi");
            fs::create_dir_all(&pi)
                .with_context(|| format!("failed to create {}", pi.display()))?;
        }
        Ok(())
    }

    fn dispatch(self, command: Command) -> Result<()> {
        match command {
            Command::Up { build } => self.up(build),
            Command::Build { no_cache } => self.build(no_cache),
            Command::Down { purge } => self.down(purge),
            Command::Shell => self.shell(),
            Command::Exec { cmd } => self.exec_in_stack(&cmd),
            Command::Run { cmd } => self.run_one_shot(&cmd),
            Command::Logs { follow } => self.logs(follow),
            Command::Completion { .. } => {
                unreachable!("completion is handled before dispatch")
            }
        }
    }

    fn up(&self, force_build: bool) -> Result<()> {
        self.start_detached(force_build)?;
        // Attach through the engine's native path instead of `compose up`:
        // some compose backends (notably docker-compose talking to the
        // podman docker-compat socket) do not stream a long-running
        // container's TTY, leaving the terminal empty until the attach
        // stream is closed with Ctrl+C.
        let argv = vec![
            self.resolved.engine.binary().to_string(),
            "attach".to_string(),
            self.container_name(),
        ];
        self.exec(&argv)
    }

    /// Pull/build as needed, then `compose up -d` and wait until the
    /// container is running, surfacing entrypoint crashes early (with logs)
    /// instead of attaching to a dead container.
    fn start_detached(&self, force_build: bool) -> Result<()> {
        self.ensure_pi_dir()?;
        let tag = self.image.clone();
        let path_env = std::env::var("PATH").unwrap_or_default();
        let exists = engine::image_exists(&self.resolved, &tag, &path_env);
        if force_build || (!self.custom_image && !exists) {
            // Local Dockerfile build (also the explicit --build path, even
            // with a custom image reference).
            let mut argv = self.compose_cmd(&[]);
            argv.push("build".to_string());
            self.exec(&argv)?;
        } else if self.custom_image && !exists {
            // Registry/prebuilt image not present locally: pull instead of build.
            let mut argv = self.compose_cmd(&[]);
            argv.push("pull".to_string());
            self.exec(&argv)?;
        } else if self.dry_run {
            eprintln!("ai-sandbox: image {tag} available; skipping build/pull");
        }
        let mut argv = self.compose_with_env()?;
        argv.push("up".to_string());
        argv.push("-d".to_string());
        self.exec(&argv)?;
        if !self.dry_run {
            self.wait_for_running(&self.container_name())?;
        }
        Ok(())
    }

    /// The compose stack's explicit `container_name`, which `up`/`shell`
    /// use for native engine attach/exec.
    fn container_name(&self) -> String {
        format!("ai-sandbox-{}", scaffold::slug(&self.project_dir))
    }

    /// `<engine> inspect -f {{.State.Status}} <name>`; works for containers
    /// created through the docker-compat API too (same engine store).
    fn engine_status(&self, name: &str) -> Result<String> {
        let bin = self.resolved.engine.binary();
        let out = ProcessCommand::new(bin)
            .args(["inspect", "-f", "{{.State.Status}}", name])
            .output()
            .with_context(|| format!("failed to run {bin} inspect"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            bail!("{bin} inspect {name} failed: {stderr}");
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// Poll until the container reaches "running"; if the entrypoint died
    /// (exited/dead), dump the stack logs and fail with an actionable error.
    fn wait_for_running(&self, name: &str) -> Result<()> {
        for _ in 0..20 {
            match self.engine_status(name)?.as_str() {
                "running" => return Ok(()),
                "exited" | "dead" => {
                    let mut argv = self.compose_cmd(&[]);
                    argv.push("logs".to_string());
                    argv.push("sandbox".to_string());
                    let _ = self.exec(&argv); // best effort: surface the crash
                    bail!("container {name} exited before becoming ready; see logs above");
                }
                // "created", "paused", or a transient empty reply: keep waiting.
                _ => std::thread::sleep(std::time::Duration::from_millis(500)),
            }
        }
        bail!("container {name} did not start within 10s; check `ai-sandbox logs`");
    }

    fn build(&self, no_cache: bool) -> Result<()> {
        let mut argv = self.compose_cmd(&[]);
        argv.push("build".to_string());
        if no_cache {
            argv.push("--no-cache".to_string());
        }
        self.exec(&argv)
    }

    fn down(&self, purge: bool) -> Result<()> {
        let mut argv = self.compose_cmd(&[]);
        argv.push("down".to_string());
        if purge {
            argv.push("--volumes".to_string());
        }
        self.exec(&argv)
    }

    fn shell(&self) -> Result<()> {
        // Start the stack if needed, then drop into a shell through the
        // engine's native exec path — compose `run`'s attach path has the
        // same TTY-streaming pitfalls as `compose up` on some backends.
        self.start_detached(false)?;
        let argv = vec![
            self.resolved.engine.binary().to_string(),
            "exec".to_string(),
            "-it".to_string(),
            self.container_name(),
            "bash".to_string(),
        ];
        self.exec(&argv)
    }

    fn exec_in_stack(&self, cmd: &[String]) -> Result<()> {
        let cmd = strip_separator(cmd);
        if cmd.is_empty() {
            bail!("exec requires a command");
        }
        let mut argv = self.compose_with_env()?;
        argv.extend(["exec".to_string(), "-T".to_string(), "sandbox".to_string()]);
        argv.extend(cmd.iter().cloned());
        self.exec(&argv)
    }

    fn run_one_shot(&self, cmd: &[String]) -> Result<()> {
        self.ensure_pi_dir()?;
        let cmd = strip_separator(cmd);
        if cmd.is_empty() {
            bail!("run requires a command");
        }
        let mut argv = self.compose_with_env()?;
        argv.extend(["run".to_string(), "--rm".to_string(), "sandbox".to_string()]);
        argv.extend(cmd.iter().cloned());
        self.exec(&argv)
    }

    fn logs(&self, follow: bool) -> Result<()> {
        let mut argv = self.compose_cmd(&[]);
        argv.push("logs".to_string());
        if follow {
            argv.push("-f".to_string());
        }
        argv.push("sandbox".to_string());
        self.exec(&argv)
    }
}

/// Drop a leading `--` separator so `exec -- cmd` and `exec cmd` behave alike.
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
            if arg.chars().any(|c| {
                c.is_whitespace() || matches!(c, '"' | '\'' | '$' | '\\' | '*' | '?' | '[')
            }) {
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
            "compose".to_string(),
            "-f".to_string(),
            ".ai-sandbox/compose.yaml".to_string(),
            "up".to_string(),
        ];
        assert_eq!(
            shell_join(&argv),
            "podman compose -f .ai-sandbox/compose.yaml up"
        );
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
