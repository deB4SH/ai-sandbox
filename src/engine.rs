use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Result, bail};

use crate::cli::EngineArg;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    Podman,
    Docker,
}

impl Engine {
    pub fn binary(self) -> &'static str {
        match self {
            Engine::Podman => "podman",
            Engine::Docker => "docker",
        }
    }
}

/// A resolved container engine: which CLI is in use, where it lives, and its
/// version. The sandbox drives the engine's own `run`/`build`/`pull` commands
/// directly — no compose backend involved.
#[derive(Debug)]
pub struct Resolved {
    pub engine: Engine,
    /// Path of the engine binary as found on PATH.
    pub engine_path: PathBuf,
    /// First line of `<engine> --version`, if the probe succeeded.
    pub engine_version: Option<String>,
}

/// Locate `name` as an executable on a PATH-style string.
fn find_on_path(name: &str, path_env: &str) -> Option<std::path::PathBuf> {
    std::env::split_paths(path_env)
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// Run `args` against `program` and report whether it exited successfully.
fn probe(program: &Path, args: &[&str]) -> bool {
    Command::new(program)
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Run `args`, returning trimmed stdout on success.
fn probe_stdout(program: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        None
    }
}

/// Whether the podman runtime is rootless.
///
/// Rootless podman maps only container uid 0 to the host user; arbitrary
/// container uids land in unmapped subuid/subgid ranges and cannot write
/// bind-mounted host files. Unrecognized output is treated as "not rootless"
/// (the conservative default: host uid).
pub fn rootless_podman(resolved: &Resolved, path_env: &str) -> bool {
    if resolved.engine != Engine::Podman {
        return false;
    }
    let Some(engine_path) = find_on_path(Engine::Podman.binary(), path_env) else {
        return false;
    };
    probe_stdout(
        &engine_path,
        &["info", "--format", "{{.Host.Security.Rootless}}"],
    )
    .map(|out| out.trim() == "true")
    .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Engine resolution
// ---------------------------------------------------------------------------

/// First line of `<engine> --version`, if the probe succeeded.
fn engine_version(engine_path: &Path) -> Option<String> {
    let out = Command::new(engine_path).arg("--version").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let version = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .to_string();
    if version.is_empty() {
        None
    } else {
        Some(version)
    }
}

/// Resolve the container engine: the `podman` or `docker` CLI on PATH.
///
/// `path_env` is a PATH-style string; passing it explicitly keeps detection
/// unit-testable with stub executables.
pub fn resolve(engine_arg: EngineArg, path_env: &str) -> Result<Resolved> {
    let engine = match engine_arg {
        EngineArg::Auto => {
            if find_on_path("podman", path_env).is_some() {
                Engine::Podman
            } else if find_on_path("docker", path_env).is_some() {
                Engine::Docker
            } else {
                bail!("no container engine found on PATH; install podman or docker");
            }
        }
        EngineArg::Podman => {
            if find_on_path("podman", path_env).is_none() {
                bail!("podman not found on PATH (requested via --engine podman)");
            }
            Engine::Podman
        }
        EngineArg::Docker => {
            if find_on_path("docker", path_env).is_none() {
                bail!("docker not found on PATH (requested via --engine docker)");
            }
            Engine::Docker
        }
    };

    let engine_path = find_on_path(engine.binary(), path_env)
        .unwrap_or_else(|| PathBuf::from(engine.binary()));
    let engine_version = engine_version(&engine_path);

    Ok(Resolved {
        engine,
        engine_path,
        engine_version,
    })
}

/// Check whether an image tag exists locally, using the resolved engine.
pub fn image_exists(resolved: &Resolved, tag: &str, path_env: &str) -> bool {
    let Some(engine_path) = find_on_path(resolved.engine.binary(), path_env) else {
        return false;
    };
    let args: Vec<&str> = match resolved.engine {
        Engine::Podman => vec!["image", "exists", tag],
        Engine::Docker => vec!["image", "inspect", tag],
    };
    probe(&engine_path, &args)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use tempfile::TempDir;

    use super::*;

    fn stub_dir() -> TempDir {
        TempDir::new().expect("tempdir")
    }

    fn stub(dir: &Path, name: &str, body: &str) {
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write stub");
        let mut perms = fs::metadata(&path).expect("metadata").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).expect("chmod");
    }

    fn path_of(dir: &Path) -> String {
        dir.to_string_lossy().into_owned()
    }

    const ALWAYS_OK: &str = "exit 0";

    fn resolved_stub(engine: Engine) -> Resolved {
        Resolved {
            engine,
            engine_path: PathBuf::from(engine.binary()),
            engine_version: None,
        }
    }

    #[test]
    fn auto_prefers_podman() {
        let dir = stub_dir();
        stub(dir.path(), "podman", ALWAYS_OK);
        stub(dir.path(), "docker", ALWAYS_OK);
        let resolved = resolve(EngineArg::Auto, &path_of(dir.path())).expect("resolve");
        assert_eq!(resolved.engine, Engine::Podman);
    }

    #[test]
    fn auto_falls_back_to_docker() {
        let dir = stub_dir();
        stub(dir.path(), "docker", ALWAYS_OK);
        let resolved = resolve(EngineArg::Auto, &path_of(dir.path())).expect("resolve");
        assert_eq!(resolved.engine, Engine::Docker);
    }

    #[test]
    fn no_engine_errors() {
        let dir = stub_dir();
        let err = resolve(EngineArg::Auto, &path_of(dir.path()))
            .expect_err("should fail")
            .to_string();
        assert!(err.contains("no container engine"), "{err}");
    }

    #[test]
    fn explicit_engine_missing_errors() {
        let dir = stub_dir();
        stub(dir.path(), "docker", ALWAYS_OK);
        let err = resolve(EngineArg::Podman, &path_of(dir.path()))
            .expect_err("should fail")
            .to_string();
        assert!(err.contains("podman not found"), "{err}");
    }

    #[test]
    fn resolve_stores_engine_path_and_version() {
        let dir = stub_dir();
        stub(
            dir.path(),
            "podman",
            "if [ \"$1\" = --version ]; then echo 'podman version 5.99.0'; fi\nexit 0",
        );
        let path = path_of(dir.path());
        let resolved = resolve(EngineArg::Podman, &path).expect("resolve");
        assert_eq!(resolved.engine_path, dir.path().join("podman"));
        assert_eq!(
            resolved.engine_version.as_deref(),
            Some("podman version 5.99.0")
        );
    }

    #[test]
    fn resolve_version_probe_failure_is_tolerated() {
        let dir = stub_dir();
        stub(dir.path(), "podman", "exit 0"); // --version prints nothing, exits 0
        let resolved = resolve(EngineArg::Podman, &path_of(dir.path())).expect("resolve");
        assert_eq!(resolved.engine_version, None);
    }

    #[test]
    fn image_exists_probes_engine_subcommand() {
        let dir = stub_dir();
        // Stub records its arguments and only succeeds for `image exists <tag>`.
        let log = dir.path().join("calls.log");
        let log_str = log.to_string_lossy().into_owned();
        stub(
            dir.path(),
            "podman",
            &format!(
                "echo \"$@\" >> {log_str}\nif [ \"$1\" = image ] && [ \"$2\" = exists ] && [ \"$3\" = localhost/x:latest ]; then exit 0; fi\nexit 1"
            ),
        );
        let resolved = resolved_stub(Engine::Podman);
        let path = path_of(dir.path());
        assert!(image_exists(&resolved, "localhost/x:latest", &path));
        assert!(!image_exists(&resolved, "other", &path));
        let calls = fs::read_to_string(&log).expect("call log");
        assert!(calls.contains("image exists localhost/x:latest"), "{calls}");
        assert!(calls.contains("image exists other"), "{calls}");
    }

    #[test]
    fn rootless_detection_from_podman_info() {
        let resolved = resolved_stub(Engine::Podman);

        let dir = stub_dir();
        stub(
            dir.path(),
            "podman",
            "if [ \"$1\" = info ]; then echo true; fi\nexit 0",
        );
        assert!(rootless_podman(&resolved, &path_of(dir.path())));

        let dir = stub_dir();
        stub(
            dir.path(),
            "podman",
            "if [ \"$1\" = info ]; then echo false; fi\nexit 0",
        );
        assert!(!rootless_podman(&resolved, &path_of(dir.path())));

        // Unparseable/failing probe -> conservative default (not rootless).
        let dir = stub_dir();
        stub(dir.path(), "podman", "exit 1");
        assert!(!rootless_podman(&resolved, &path_of(dir.path())));
    }
}