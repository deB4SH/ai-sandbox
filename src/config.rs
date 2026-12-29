use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::cli::EngineArg;
use crate::scaffold::SANDBOX_DIR;

/// Default Git repository used when no project or CLI override is configured.
pub const DEFAULT_SCAFFOLD_REPOSITORY: &str = "https://git.macslabs.de/Public/ai-sandbox-scaffolds";

/// Default env-var allowlist forwarded into the sandbox.
///
/// Entries ending in `*` are prefix rules; all others are exact names.
const DEFAULT_ENV_ALLOW: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "LITELLM_*",
];

/// Default host `~/.pi/agent` subdirectory names mounted into the sandbox
/// when `[pi] host_mount` / `--enable-pi-host-mount` is set. Empty by
/// default: the sandbox uses only the image's bundled pi config.
const DEFAULT_PI_HOST_MOUNT: &[&str] = &[];

#[derive(Debug)]
pub struct Config {
    pub engine: Option<EngineArg>,
    /// Default Git scaffold repository from `.ai-sandbox/config.toml`.
    pub scaffold_repository: Option<String>,
    /// Merged allowlist: defaults plus any `.ai-sandbox/config.toml` extras.
    pub env_allow: Vec<String>,
    /// Names of `~/.pi/agent` subdirectories (e.g. `sessions`, `extensions`)
    /// to mount into the sandbox; empty disables the mounts. The
    /// `--enable-pi-host-mount` flag overrides a non-empty list.
    pub pi_host_mount: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct ConfigFile {
    engine: Option<String>,
    scaffold: Option<ScaffoldSection>,
    env: Option<EnvSection>,
    pi: Option<PiSection>,
}

#[derive(Debug, Deserialize)]
struct ScaffoldSection {
    repository: Option<String>,
}

#[derive(Debug, Deserialize)]
struct EnvSection {
    allow: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct PiSection {
    host_mount: Option<Vec<String>>,
}

impl Config {
    /// Load `.ai-sandbox/config.toml` from the project dir if present,
    /// merged over the defaults. Precedence: CLI flags > config > defaults
    /// (flag handling happens in the runner).
    pub fn load(project_dir: &Path) -> Result<Config> {
        let mut cfg = Config {
            engine: None,
            scaffold_repository: None,
            env_allow: DEFAULT_ENV_ALLOW.iter().map(|s| s.to_string()).collect(),
            pi_host_mount: DEFAULT_PI_HOST_MOUNT
                .iter()
                .map(|s| s.to_string())
                .collect(),
        };
        let path = project_dir.join(SANDBOX_DIR).join("config.toml");
        if path.is_file() {
            let text = fs::read_to_string(&path)
                .with_context(|| format!("failed to read {}", path.display()))?;
            let parsed: ConfigFile = toml::from_str(&text)
                .with_context(|| format!("invalid TOML in {}", path.display()))?;
            if let Some(engine) = parsed.engine {
                cfg.engine = Some(parse_engine(&engine)?);
            }
            if let Some(repository) = parsed.scaffold.and_then(|scaffold| scaffold.repository) {
                let repository = repository.trim();
                if repository.is_empty() {
                    bail!(
                        "invalid scaffold repository in {} (expected a non-empty URL or path)",
                        path.display()
                    );
                }
                cfg.scaffold_repository = Some(repository.to_string());
            }
            if let Some(allow) = parsed.env.and_then(|env| env.allow) {
                cfg.env_allow.extend(allow);
            }
            if let Some(host_mount) = parsed.pi.and_then(|pi| pi.host_mount) {
                cfg.pi_host_mount = parse_pi_host_mount(&host_mount, &path)?;
            }
        }
        Ok(cfg)
    }

    /// Whether an environment variable named `name` passes the merged allowlist.
    pub fn env_allowed(&self, name: &str) -> bool {
        self.env_allow.iter().any(|rule| rule_matches(rule, name))
    }
}

/// Validate and normalize a configured list of `~/.pi/agent` subdirectory
/// names (e.g. `sessions`, `extensions`).
///
/// Entries are plain names — the paths are always anchored at
/// `~/.pi/agent/<name>` on the host and `/home/worker/.pi/agent/<name>` in
/// the container — so anything containing a path separator or `..` is
/// rejected.
fn parse_pi_host_mount(entries: &[String], path: &Path) -> Result<Vec<String>> {
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            bail!("empty pi host-mount name in {}", path.display());
        }
        if trimmed.contains('/') || trimmed.contains('\\') {
            bail!(
                "invalid pi host-mount name `{trimmed}` in {} \
(eexpected a plain name like `sessions`; the path ~/.pi/agent/<name> is built automatically)",
                path.display()
            );
        }
        if trimmed == "." || trimmed == ".." {
            bail!(
                "invalid pi host-mount name `{trimmed}` in {}",
                path.display()
            );
        }
        out.push(trimmed.to_string());
    }
    Ok(out)
}

fn parse_engine(value: &str) -> Result<EngineArg> {
    match value.to_ascii_lowercase().as_str() {
        "auto" => Ok(EngineArg::Auto),
        "podman" => Ok(EngineArg::Podman),
        "docker" => Ok(EngineArg::Docker),
        other => bail!(
            "invalid engine `{other}` in .ai-sandbox/config.toml (expected auto, podman, or docker)"
        ),
    }
}

fn rule_matches(rule: &str, name: &str) -> bool {
    match rule.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => rule == name,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn defaults_apply_without_config() {
        let dir = TempDir::new().expect("tempdir");
        let cfg = Config::load(dir.path()).expect("load");
        assert_eq!(cfg.engine, None);
        assert!(cfg.env_allowed("ANTHROPIC_API_KEY"));
        assert!(cfg.env_allowed("LITELLM_BASE_URL"));
        assert!(cfg.env_allowed("LITELLM_MASTER_KEY"));
        assert!(!cfg.env_allowed("SECRET_THING"));
    }

    #[test]
    fn config_extends_allowlist_and_sets_engine() {
        let dir = TempDir::new().expect("tempdir");
        fs::create_dir_all(dir.path().join(SANDBOX_DIR)).expect("mkdir");
        fs::write(
            dir.path().join(SANDBOX_DIR).join("config.toml"),
            "engine = \"docker\"\n[env]\nallow = [\"FOO_*\", \"BAR_KEY\"]\n",
        )
        .expect("write config");
        let cfg = Config::load(dir.path()).expect("load");
        assert_eq!(cfg.engine, Some(EngineArg::Docker));
        assert!(cfg.env_allowed("FOO_BAR"));
        assert!(cfg.env_allowed("BAR_KEY"));
        assert!(cfg.env_allowed("ANTHROPIC_API_KEY")); // defaults kept
        assert!(!cfg.env_allowed("BAZ"));
    }

    #[test]
    fn scaffold_repository_defaults_to_unset() {
        let dir = TempDir::new().expect("tempdir");
        let cfg = Config::load(dir.path()).expect("load");
        assert_eq!(cfg.scaffold_repository, None);
        assert_eq!(
            DEFAULT_SCAFFOLD_REPOSITORY,
            "https://git.macslabs.de/Public/ai-sandbox-scaffolds"
        );
    }

    #[test]
    fn scaffold_repository_is_loaded_from_project_config() {
        let dir = TempDir::new().expect("tempdir");
        fs::create_dir_all(dir.path().join(SANDBOX_DIR)).expect("mkdir");
        fs::write(
            dir.path().join(SANDBOX_DIR).join("config.toml"),
            "[scaffold]\nrepository = \"/tmp/example-scaffolds\"\n",
        )
        .expect("write");
        let cfg = Config::load(dir.path()).expect("load");
        assert_eq!(
            cfg.scaffold_repository.as_deref(),
            Some("/tmp/example-scaffolds")
        );
    }

    #[test]
    fn blank_scaffold_repository_errors() {
        let dir = TempDir::new().expect("tempdir");
        fs::create_dir_all(dir.path().join(SANDBOX_DIR)).expect("mkdir");
        fs::write(
            dir.path().join(SANDBOX_DIR).join("config.toml"),
            "[scaffold]\nrepository = \"  \"\n",
        )
        .expect("write");
        let err = Config::load(dir.path()).expect_err("should fail");
        assert!(err.to_string().contains("invalid scaffold repository"));
    }

    #[test]
    fn pi_defaults_to_no_host_mounts() {
        let dir = TempDir::new().expect("tempdir");
        let cfg = Config::load(dir.path()).expect("load");
        assert!(cfg.pi_host_mount.is_empty());
    }

    #[test]
    fn pi_config_sets_host_mount_names() {
        let dir = TempDir::new().expect("tempdir");
        fs::create_dir_all(dir.path().join(SANDBOX_DIR)).expect("mkdir");
        fs::write(
            dir.path().join(SANDBOX_DIR).join("config.toml"),
            "[pi]\nhost_mount = [\"sessions\", \"extensions\", \"themes\"]\n",
        )
        .expect("write config");
        let cfg = Config::load(dir.path()).expect("load");
        assert_eq!(
            cfg.pi_host_mount,
            vec![
                "sessions".to_string(),
                "extensions".to_string(),
                "themes".to_string()
            ]
        );
    }

    #[test]
    fn invalid_pi_host_mount_names_error() {
        let dir = TempDir::new().expect("tempdir");
        fs::create_dir_all(dir.path().join(SANDBOX_DIR)).expect("mkdir");
        for bad in ["/absolute", "agent/extensions", "../etc", "", ".", ".."] {
            fs::write(
                dir.path().join(SANDBOX_DIR).join("config.toml"),
                format!("[pi]\nhost_mount = [\"{bad}\"]\n"),
            )
            .expect("write config");
            let err = Config::load(dir.path())
                .expect_err("should fail")
                .to_string();
            assert!(
                err.contains("invalid pi host-mount name")
                    || err.contains("empty pi host-mount name"),
                "{err}"
            );
        }
    }

    #[test]
    fn invalid_engine_errors() {
        let dir = TempDir::new().expect("tempdir");
        fs::create_dir_all(dir.path().join(SANDBOX_DIR)).expect("mkdir");
        fs::write(
            dir.path().join(SANDBOX_DIR).join("config.toml"),
            "engine = \"runc\"\n",
        )
        .expect("write config");
        let err = Config::load(dir.path())
            .expect_err("should fail")
            .to_string();
        assert!(err.contains("invalid engine"), "{err}");
    }
}
