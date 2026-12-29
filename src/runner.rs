use std::path::{Path, PathBuf};
use std::process::Command as ProcessCommand;

use anyhow::{Context, Result, bail};
use clap::Parser;

use crate::cli::{Cli, Command, EngineArg};
use crate::{completions, config, engine, scaffold, scaffold_repo, secrets};

/// Parse the CLI and dispatch to the requested subcommand.
pub fn run() -> Result<()> {
    let cli = Cli::parse();

    // Completion needs no project dir or engine: short-circuit.
    if let Some(Command::Completion { shell }) = cli.command.as_ref() {
        return completions::generate(*shell);
    }

    let project_dir = match cli.project_dir.clone() {
        Some(dir) => dir,
        None => std::env::current_dir().context("could not determine current directory")?,
    };
    let project_dir = project_dir
        .canonicalize()
        .with_context(|| format!("project directory {} does not exist", project_dir.display()))?;

    let cfg = config::Config::load(&project_dir)?;

    // Listing registry metadata is independent of image selection, secrets,
    // and container engines. In particular, do not fast-forward the cache or
    // require a flavor even when the invocation is non-interactive.
    if cli.list_flavors {
        let repository = configured_scaffold_repository(&cli, &cfg, &project_dir)?;
        for flavor in scaffold_repo::list_flavors(&repository)? {
            println!("{flavor}");
        }
        return Ok(());
    }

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

    scaffold::note_legacy_compose(&project_dir);
    let slug = scaffold::slug(&project_dir);
    let source = resolve_image_source(&cli, &cfg, &project_dir, &slug)?;
    // Host pi config: opt-in mounts of ~/.pi/agent subdirectories. A
    // non-empty flag list wins; otherwise .ai-sandbox/config.toml decides.
    let pi_host_mount: Vec<String> = {
        let names: Vec<String> = cli
            .enable_pi_host_mount
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if names.is_empty() {
            cfg.pi_host_mount.clone()
        } else {
            names
        }
    };
    // Container identity: rootless podman gets a keep-id userns mapping onto
    // the image's worker uid/gid; everywhere else the host uid/gid. A
    // user-exported SANDBOX_UID/SANDBOX_GID pair always overrides that.
    let identity = identity_args(engine::rootless_podman(&resolved, &path_env));
    let ctx = Ctx {
        resolved,
        project_dir,
        config: cfg,
        dry_run: cli.dry_run,
        source,
        identity,
        secrets,
        pi_host_mount,
    };
    ctx.dispatch(cli.command.unwrap_or(Command::Up { build: false }))
}

/// uid/gid of the sandbox image's `worker` user (vendored pi-mage Dockerfile:
/// `groupadd -g 1001 worker && useradd -u 1001 -g worker`).
const WORKER_UID: &str = "1001";
const WORKER_GID: &str = "1001";

/// Base directory of pi's config inside the sandbox image.
const CONTAINER_PI_BASE: &str = "/home/worker/.pi";

/// Engine mount arguments for the enabled host `~/.pi/agent` directories.
///
/// Each `names` entry is a plain subdirectory name (e.g. `sessions`,
/// `extensions`): for every name whose `$HOME/.pi/agent/<name>` exists as a
/// directory, emits a `-v <host>:/home/worker/.pi/agent/<name>:z` pair.
/// A missing `$HOME`, a missing `~/.pi`, or a missing individual directory
/// is skipped silently. The `.pi` root is never mounted: the image ships
/// pi config and npm-installed extensions under `/home/worker/.pi/agent`,
/// which a root mount would shadow.
fn pi_mount_args(names: &[String], home: Option<&Path>, container_base: &str) -> Vec<String> {
    if names.is_empty() {
        return Vec::new();
    }
    let Some(home) = home else {
        return Vec::new();
    };
    let host_agent = home.join(".pi").join("agent");
    if !host_agent.is_dir() {
        return Vec::new();
    }
    let mut argv = Vec::new();
    for name in names {
        let host_dir = host_agent.join(name);
        if host_dir.is_dir() {
            argv.push("-v".to_string());
            argv.push(format!(
                "{}:{container_base}/agent/{name}:z",
                host_dir.display()
            ));
        }
    }
    argv
}

/// Engine identity arguments for the sandbox container.
///
/// Rootless podman maps the invoking host user into the container namespace;
/// `--userns=keep-id:uid=U,gid=G` pins that mapping to the image's `worker`
/// uid/gid, so the container runs as the image intends (`USER worker`) and
/// files created in bind mounts stay owned by the host user.
///
/// Elsewhere (docker, rootful podman) there is no user-namespace mapping to
/// speak of, so the container runs directly as the host uid/gid, keeping
/// bind-mounted files user-owned.
fn identity_args(rootless_podman: bool) -> Vec<String> {
    let uid = std::env::var("SANDBOX_UID")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let gid = std::env::var("SANDBOX_GID")
        .ok()
        .filter(|s| !s.trim().is_empty());
    identity_args_for(rootless_podman, uid, gid)
}

/// Pure identity-argument logic, split out for parallel-safe unit testing.
///
/// An explicitly exported SANDBOX_UID/SANDBOX_GID pair (both set) always
/// wins: the container then runs directly as that uid/gid under every engine.
fn identity_args_for(
    rootless_podman: bool,
    uid_override: Option<String>,
    gid_override: Option<String>,
) -> Vec<String> {
    if let (Some(uid), Some(gid)) = (uid_override, gid_override) {
        return vec!["--user".to_string(), format!("{uid}:{gid}")];
    }
    if rootless_podman {
        return vec![
            "--userns".to_string(),
            format!("keep-id:uid={WORKER_UID},gid={WORKER_GID}"),
        ];
    }
    let uid = unsafe { libc::getuid() };
    let gid = unsafe { libc::getgid() };
    vec!["--user".to_string(), format!("{uid}:{gid}")]
}

/// Resolve the configured registry using the same precedence for listing and
/// for selecting an image.
fn configured_scaffold_repository(
    cli: &Cli,
    cfg: &config::Config,
    project_dir: &Path,
) -> Result<String> {
    let repository = cli
        .scaffold_repo
        .as_deref()
        .or(cfg.scaffold_repository.as_deref())
        .unwrap_or(config::DEFAULT_SCAFFOLD_REPOSITORY);
    scaffold_repo::normalize_repository(repository, project_dir)
}

/// Resolve the image source before any build or container startup.
fn resolve_image_source(
    cli: &Cli,
    cfg: &config::Config,
    project_dir: &Path,
    slug: &str,
) -> Result<ImageSource> {
    if let Some(image) = cli
        .image
        .as_deref()
        .map(str::trim)
        .filter(|image| !image.is_empty())
    {
        return Ok(ImageSource::External(image.to_string()));
    }

    let explicit_scaffold = cli.scaffold_repo.is_some() || cli.flavor.is_some();
    if !explicit_scaffold {
        if let Some(image) = std::env::var("AI_SANDBOX_IMAGE")
            .ok()
            .map(|image| image.trim().to_string())
            .filter(|image| !image.is_empty())
        {
            return Ok(ImageSource::External(image));
        }
        if scaffold::custom_dockerfile(project_dir)?.is_some() {
            return Ok(ImageSource::Local {
                image: format!("localhost/ai-sandbox:{slug}"),
                directory: PathBuf::from(scaffold::SANDBOX_DIR),
                dockerfile: PathBuf::from(scaffold::SANDBOX_DIR).join("Dockerfile"),
            });
        }
    }

    let repository = configured_scaffold_repository(cli, cfg, project_dir)?;
    let selected = scaffold_repo::resolve(&repository, cli.flavor.as_deref())?;
    let image = scaffold_repo::image_reference(slug, &selected);
    Ok(ImageSource::Git { image, selected })
}

/// The three supported ways to obtain the image used by a command.
enum ImageSource {
    External(String),
    Local {
        image: String,
        directory: PathBuf,
        dockerfile: PathBuf,
    },
    Git {
        image: String,
        selected: scaffold_repo::Scaffold,
    },
}

impl ImageSource {
    fn image(&self) -> &str {
        match self {
            Self::External(image) | Self::Local { image, .. } | Self::Git { image, .. } => image,
        }
    }

    fn build_argv(
        &self,
        resolved: &engine::Resolved,
        no_cache: bool,
        project_dir: &Path,
    ) -> Result<Vec<String>> {
        let (directory, dockerfile) = match self {
            Self::External(_) => {
                let directory = PathBuf::from(scaffold::SANDBOX_DIR);
                let dockerfile = directory.join(scaffold::DOCKERFILE_NAME);
                if !project_dir.join(&dockerfile).is_file() {
                    bail!(
                        "building with --image requires an existing .ai-sandbox/Dockerfile; \
                         use up without --build to pull the prebuilt image"
                    );
                }
                (directory, dockerfile)
            }
            Self::Local {
                directory,
                dockerfile,
                ..
            } => (directory.clone(), dockerfile.clone()),
            Self::Git { selected, .. } => (
                selected.flavor_dir.clone(),
                selected.flavor_dir.join("Dockerfile"),
            ),
        };
        let mut argv = vec![resolved.engine.binary().to_string(), "build".to_string()];
        if no_cache {
            argv.push("--no-cache".to_string());
        }
        argv.push("-t".to_string());
        argv.push(self.image().to_string());
        argv.push("-f".to_string());
        argv.push(dockerfile.to_string_lossy().into_owned());
        argv.push(directory.to_string_lossy().into_owned());
        Ok(argv)
    }
}

struct Ctx {
    resolved: engine::Resolved,
    project_dir: PathBuf,
    config: config::Config,
    dry_run: bool,
    /// Effective image source and its build/pull behavior.
    source: ImageSource,
    /// Engine identity arguments (`--userns keep-id:...` or `--user uid:gid`).
    identity: Vec<String>,
    /// Entries from --secrets-file / AI_SANDBOX_SECRETS_FILE, forwarded into
    /// the container regardless of the allowlist (the file is the grant).
    secrets: Vec<secrets::Secret>,
    /// Names of ~/.pi/agent subdirectories to mount into the sandbox
    /// (empty: no pi host mounts).
    pi_host_mount: Vec<String>,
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
        // Local scaffold paths are project-relative; keep engine commands
        // anchored there even when --project-dir differs from the cwd.
        cmd.current_dir(&self.project_dir);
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

    /// Build the `engine run --rm` argv for the sandbox container.
    ///
    /// The container is ephemeral: `--rm` removes it as soon as the session
    /// ends. `entrypoint` overrides the image's pi entrypoint (used by
    /// `shell` and `run`); `cmd` are the container command arguments.
    fn run_argv(&self, interactive: bool, entrypoint: Option<&str>, cmd: &[String]) -> Vec<String> {
        if self.dry_run {
            let names = self.forwarded_env();
            if !names.is_empty() {
                eprintln!("ai-sandbox: will forward env vars: {}", names.join(", "));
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
        // Container identity: rootless podman maps the host user onto the
        // image's worker uid/gid; elsewhere run as the host uid/gid.
        argv.extend(self.identity.iter().cloned());
        // The project at /workspace.
        argv.push("-v".to_string());
        argv.push(format!("{}:/workspace:z", self.project_dir.display()));
        // Opt-in host pi config: the enabled names resolve to
        // $HOME/.pi/agent/<name> on the host and /home/worker/.pi/agent/<name>
        // in the container. The .pi root is never mounted — the image ships
        // pi config and npm-installed extensions in /home/worker/.pi/agent,
        // and a root mount would shadow them. Missing $HOME, ~/.pi/agent, or
        // individual names are skipped silently.
        let pi_mounts = pi_mount_args(
            &self.pi_host_mount,
            std::env::var_os("HOME").as_deref().map(Path::new),
            CONTAINER_PI_BASE,
        );
        if self.dry_run && !pi_mounts.is_empty() {
            eprintln!("ai-sandbox: mounting host pi directories into {CONTAINER_PI_BASE}/agent");
        }
        argv.extend(pi_mounts);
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
        argv.push(self.source.image().to_string());
        argv.extend(cmd.iter().cloned());
        argv
    }

    /// `engine build` argv for the selected local or Git scaffold.
    fn build_argv(&self, no_cache: bool) -> Result<Vec<String>> {
        self.source
            .build_argv(&self.resolved, no_cache, &self.project_dir)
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
        let path_env = std::env::var("PATH").unwrap_or_default();
        let image = self.source.image().to_string();
        let exists = engine::image_exists(&self.resolved, &image, &path_env);
        match &self.source {
            ImageSource::External(_) => {
                if force_build {
                    // Preserve the legacy explicit-build escape hatch: build
                    // an existing local Dockerfile under the requested tag.
                    self.exec(&self.build_argv(false)?)?;
                } else if !exists {
                    let argv = [
                        self.resolved.engine.binary().to_string(),
                        "pull".to_string(),
                        image.clone(),
                    ];
                    self.exec(&argv)?;
                }
            }
            ImageSource::Local { .. } | ImageSource::Git { .. } => {
                if force_build || !exists {
                    self.exec(&self.build_argv(false)?)?;
                }
            }
        }
        if self.dry_run && exists && !force_build {
            eprintln!("ai-sandbox: image {image} available; skipping build/pull");
        }
        Ok(())
    }

    fn build(&self, no_cache: bool) -> Result<()> {
        self.exec(&self.build_argv(no_cache)?)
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
    use std::fs;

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

    fn subdirs() -> Vec<String> {
        vec![
            "sessions".to_string(),
            "extensions".to_string(),
            "themes".to_string(),
        ]
    }

    #[test]
    fn pi_mounts_empty_names_emit_nothing() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let host = dir.path().join(".pi/agent/extensions");
        fs::create_dir_all(&host).expect("mkdir");
        assert!(pi_mount_args(&[], Some(dir.path()), CONTAINER_PI_BASE).is_empty());
    }

    #[test]
    fn pi_mounts_missing_home_or_pi_skip_silently() {
        // No $HOME at all.
        assert!(pi_mount_args(&subdirs(), None, CONTAINER_PI_BASE).is_empty());
        // $HOME set but no ~/.pi there.
        let dir = tempfile::TempDir::new().expect("tempdir");
        assert!(pi_mount_args(&subdirs(), Some(dir.path()), CONTAINER_PI_BASE).is_empty());
    }

    #[test]
    fn pi_mounts_existing_names_only() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let ext = dir.path().join(".pi/agent/extensions");
        fs::create_dir_all(&ext).expect("mkdir agent/extensions");
        // sessions and themes deliberately absent.
        let args = pi_mount_args(&subdirs(), Some(dir.path()), CONTAINER_PI_BASE);
        assert_eq!(
            args,
            vec![
                "-v".to_string(),
                format!("{}:/home/worker/.pi/agent/extensions:z", ext.display()),
            ]
        );
    }

    #[test]
    fn pi_mounts_multiple_names_in_order() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        for name in ["sessions", "extensions", "themes"] {
            fs::create_dir_all(dir.path().join(".pi/agent").join(name)).expect("mkdir");
        }
        let args = pi_mount_args(&subdirs(), Some(dir.path()), CONTAINER_PI_BASE);
        assert_eq!(args.len(), 6);
        for (i, name) in ["sessions", "extensions", "themes"].iter().enumerate() {
            assert_eq!(args[i * 2], "-v");
            assert!(
                args[i * 2 + 1].ends_with(&format!(":/home/worker/.pi/agent/{name}:z")),
                "{}",
                args[i * 2 + 1]
            );
        }
    }

    #[test]
    fn identity_rootless_podman_maps_host_user_to_image_worker() {
        // The container runs as the image's USER worker via a keep-id mapping.
        assert_eq!(
            identity_args_for(true, None, None),
            vec![
                "--userns".to_string(),
                "keep-id:uid=1001,gid=1001".to_string()
            ]
        );
    }

    #[test]
    fn identity_other_engines_use_host_uid() {
        let uid = unsafe { libc::getuid() }.to_string();
        let gid = unsafe { libc::getgid() }.to_string();
        assert_eq!(
            identity_args_for(false, None, None),
            vec!["--user".to_string(), format!("{uid}:{gid}")]
        );
    }

    #[test]
    fn identity_explicit_override_wins() {
        // A user-exported SANDBOX_UID/SANDBOX_GID pair overrides the automatic
        // choice under every engine (e.g. 0/0 forces container root).
        assert_eq!(
            identity_args_for(true, Some("4242".into()), Some("4343".into())),
            vec!["--user".to_string(), "4242:4343".to_string()]
        );
        assert_eq!(
            identity_args_for(false, Some("0".into()), Some("0".into())),
            vec!["--user".to_string(), "0:0".to_string()]
        );
    }

    #[test]
    fn identity_partial_override_falls_back_to_automatic() {
        // Only one of the pair set: not an override, use the automatic choice.
        let args = identity_args_for(true, Some("1".into()), None);
        assert_eq!(args[0], "--userns");
        let args = identity_args_for(true, None, Some("1".into()));
        assert_eq!(args[0], "--userns");
    }
}
