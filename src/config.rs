use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::cli::EngineArg;
use crate::scaffold::SANDBOX_DIR;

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

#[derive(Debug)]
pub struct Config {
    pub engine: Option<EngineArg>,
    /// Merged allowlist: defaults plus any `.ai-sandbox/config.toml` extras.
    pub env_allow: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct ConfigFile {
    engine: Option<String>,
    env: Option<EnvSection>,
}

#[derive(Debug, Deserialize)]
struct EnvSection {
    allow: Option<Vec<String>>,
}

impl Config {
    /// Load `.ai-sandbox/config.toml` from the project dir if present,
    /// merged over the defaults. Precedence: CLI flags > config > defaults
    /// (flag handling happens in the runner).
    pub fn load(project_dir: &Path) -> Result<Config> {
        let mut cfg = Config {
            engine: None,
            env_allow: DEFAULT_ENV_ALLOW.iter().map(|s| s.to_string()).collect(),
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
            if let Some(allow) = parsed.env.and_then(|env| env.allow) {
                cfg.env_allow.extend(allow);
            }
        }
        Ok(cfg)
    }

    /// Whether an environment variable named `name` passes the merged allowlist.
    pub fn env_allowed(&self, name: &str) -> bool {
        self.env_allow.iter().any(|rule| rule_matches(rule, name))
    }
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
