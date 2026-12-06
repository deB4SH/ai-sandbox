use std::path::Path;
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

    fn standalone_compose(self) -> &'static str {
        match self {
            Engine::Podman => "podman-compose",
            Engine::Docker => "docker-compose",
        }
    }
}

/// A resolved engine plus the compose command used to drive it.
#[derive(Debug)]
pub struct Resolved {
    pub engine: Engine,
    /// Command prefix for compose invocations, e.g. `["podman", "compose"]`
    /// or `["podman-compose"]`.
    pub compose: Vec<String>,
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

/// Run `args`, returning trimmed stderr output on failure.
fn probe_captured(program: &Path, args: &[&str]) -> std::result::Result<(), String> {
    let out = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("failed to execute {}: {e}", program.display()))?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if stderr.is_empty() {
        Err(format!("exit status: {}", out.status))
    } else {
        Err(stderr)
    }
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
/// (the conservative default: host uid, as before).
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

/// If `docker_host` names a unix socket, return its path. Other schemes
/// (tcp://, ssh://) cannot be validated on the filesystem.
fn unix_socket_of(docker_host: &str) -> Option<&str> {
    docker_host.strip_prefix("unix://")
}

/// Actionable guidance for a DOCKER_HOST pointing at a missing unix socket.
fn docker_host_problem(host: &str) -> String {
    format!(
        "DOCKER_HOST is set to {host}, but that socket file does not exist.\n\
         \n\
         hint: docker and docker-compose connect to that endpoint, so nothing can\n\
         hint: start. With rootless podman it is provided by the podman socket\n\
         hint: service (it speaks the Docker API) — enable it, then re-run:\n\
         hint:\n\
         hint:     systemctl --user enable --now podman.socket\n\
         hint:\n\
         hint: If this DOCKER_HOST is stale or wrong, fix or unset it."
    )
}

/// Actionable guidance when the resolved compose backend is the standalone
/// `docker-compose`, which always requires a Docker API endpoint. Returns
/// `None` when an endpoint is configured (a missing one is reported by the
/// DOCKER_HOST check) or the default socket exists.
fn standalone_compose_problem(
    compose: &[String],
    docker_host: Option<&str>,
    default_socket_exists: bool,
) -> Option<String> {
    if compose.first().map(String::as_str) != Some("docker-compose") {
        return None;
    }
    if docker_host.is_some() || default_socket_exists {
        return None;
    }
    Some(
        "compose backend `docker-compose` needs a Docker API endpoint, but \n\
         hint: DOCKER_HOST is unset and /var/run/docker.sock does not exist.\n\
         hint:\n\
         hint: - start your Docker daemon, or\n\
         hint: - with podman: `systemctl --user enable --now podman.socket` and set\n\
         hint:   DOCKER_HOST=unix:///run/user/$UID/podman/podman.sock, or\n\
         hint: - install podman-compose (talks to podman directly, no socket needed)."
            .to_string(),
    )
}

/// Validate the engine/compose environment before running anything, turning
/// the classic podman-as-docker misconfigurations into actionable errors.
///
/// The live engine probe is skipped under `--dry-run`; the environment checks
/// are pure filesystem/env inspection and always run.
pub fn preflight(resolved: &Resolved, path_env: &str, dry_run: bool) -> Result<()> {
    // 1. An explicitly configured DOCKER_HOST must name an existing socket.
    //    `podman compose` shims often delegate to docker-compose, which then
    //    fails with a raw "Cannot connect to the Docker daemon" when the
    //    podman socket service was never enabled.
    if let Ok(host) = std::env::var("DOCKER_HOST")
        && let Some(socket) = unix_socket_of(&host)
        && !Path::new(socket).exists()
    {
        bail!("{}", docker_host_problem(&host));
    }

    // 2. Standalone docker-compose without any endpoint configured.
    if let Some(msg) = standalone_compose_problem(
        &resolved.compose,
        std::env::var("DOCKER_HOST").ok().as_deref(),
        Path::new("/var/run/docker.sock").exists(),
    ) {
        bail!("{msg}");
    }

    // 3. The engine itself must be usable (live probe).
    if !dry_run {
        let Some(engine_path) = find_on_path(resolved.engine.binary(), path_env) else {
            bail!("{} not found on PATH", resolved.engine.binary());
        };
        let what = match resolved.engine {
            Engine::Podman => "the podman runtime",
            Engine::Docker => "the docker daemon",
        };
        if let Err(stderr) = probe_captured(&engine_path, &["info"]) {
            bail!(
                "`{} info` failed — {what} is not usable:\n{stderr}\n\
                 hint: check the engine's service/configuration; for rootless\n\
                 podman, `podman info --debug` prints diagnostics",
                resolved.engine.binary()
            );
        }
    }
    Ok(())
}

/// Resolve the container engine and its compose command.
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
        .unwrap_or_else(|| std::path::PathBuf::from(engine.binary()));

    // Prefer the engine's compose plugin/shim; fall back to the standalone tool.
    let compose = if probe(&engine_path, &["compose", "--version"]) {
        vec![engine.binary().to_string(), "compose".to_string()]
    } else if find_on_path(engine.standalone_compose(), path_env).is_some() {
        vec![engine.standalone_compose().to_string()]
    } else {
        bail!(
            "no compose support for {}: tried `{} compose` and `{}`; \
             install the compose plugin or the standalone compose tool",
            engine.binary(),
            engine.binary(),
            engine.standalone_compose()
        );
    };

    Ok(Resolved { engine, compose })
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
    const FAIL_ON_COMPOSE: &str = "if [ \"$1\" = compose ]; then exit 1; fi\nexit 0";

    #[test]
    fn auto_prefers_podman() {
        let dir = stub_dir();
        stub(dir.path(), "podman", ALWAYS_OK);
        stub(dir.path(), "docker", ALWAYS_OK);
        let resolved = resolve(EngineArg::Auto, &path_of(dir.path())).expect("resolve");
        assert_eq!(resolved.engine, Engine::Podman);
        assert_eq!(resolved.compose, vec!["podman", "compose"]);
    }

    #[test]
    fn auto_falls_back_to_docker() {
        let dir = stub_dir();
        stub(dir.path(), "docker", ALWAYS_OK);
        let resolved = resolve(EngineArg::Auto, &path_of(dir.path())).expect("resolve");
        assert_eq!(resolved.engine, Engine::Docker);
        assert_eq!(resolved.compose, vec!["docker", "compose"]);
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
    fn compose_falls_back_to_standalone() {
        let dir = stub_dir();
        stub(dir.path(), "podman", FAIL_ON_COMPOSE);
        stub(dir.path(), "podman-compose", ALWAYS_OK);
        let resolved = resolve(EngineArg::Auto, &path_of(dir.path())).expect("resolve");
        assert_eq!(resolved.compose, vec!["podman-compose"]);
    }

    #[test]
    fn no_compose_errors() {
        let dir = stub_dir();
        stub(dir.path(), "podman", FAIL_ON_COMPOSE);
        // No podman-compose/docker-compose stubs on PATH.
        let err = resolve(EngineArg::Auto, &path_of(dir.path()))
            .expect_err("should fail")
            .to_string();
        assert!(err.contains("compose"), "{err}");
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
        let resolved = Resolved {
            engine: Engine::Podman,
            compose: vec!["podman".into(), "compose".into()],
        };
        let path = path_of(dir.path());
        assert!(image_exists(&resolved, "localhost/x:latest", &path));
        assert!(!image_exists(&resolved, "other", &path));
        let calls = fs::read_to_string(&log).expect("call log");
        assert!(calls.contains("image exists localhost/x:latest"), "{calls}");
        assert!(calls.contains("image exists other"), "{calls}");
    }

    #[test]
    fn unix_socket_of_extracts_unix_paths() {
        assert_eq!(
            unix_socket_of("unix:///run/user/1000/podman/podman.sock"),
            Some("/run/user/1000/podman/podman.sock")
        );
        assert_eq!(unix_socket_of("tcp://localhost:2375"), None);
        assert_eq!(unix_socket_of("ssh://host"), None);
    }

    #[test]
    fn docker_host_problem_mentions_socket_service() {
        let msg = docker_host_problem("unix:///run/user/1000/podman/podman.sock");
        assert!(msg.contains("DOCKER_HOST"), "{msg}");
        assert!(
            msg.contains("unix:///run/user/1000/podman/podman.sock"),
            "{msg}"
        );
        assert!(msg.contains("podman.socket"), "{msg}");
        assert!(
            msg.contains("systemctl --user enable --now podman.socket"),
            "{msg}"
        );
    }

    #[test]
    fn standalone_compose_problem_only_for_docker_compose() {
        let docker_compose = vec!["docker-compose".to_string()];
        let podman_compose = vec!["podman-compose".to_string()];
        let shim = vec!["podman".to_string(), "compose".to_string()];

        // No endpoint configured and no default socket -> problem.
        let msg = standalone_compose_problem(&docker_compose, None, false).expect("problem");
        assert!(msg.contains("docker-compose"), "{msg}");
        assert!(msg.contains("podman.socket"), "{msg}");
        assert!(msg.contains("podman-compose"), "{msg}");

        // Default socket present, or DOCKER_HOST configured (covered by the
        // dedicated DOCKER_HOST check), or a different backend -> fine.
        assert!(standalone_compose_problem(&docker_compose, None, true).is_none());
        assert!(
            standalone_compose_problem(
                &docker_compose,
                Some("unix:///run/user/1000/podman/podman.sock"),
                false
            )
            .is_none()
        );
        assert!(standalone_compose_problem(&podman_compose, None, false).is_none());
        assert!(standalone_compose_problem(&shim, None, false).is_none());
    }

    #[test]
    fn rootless_detection_from_podman_info() {
        let resolved = Resolved {
            engine: Engine::Podman,
            compose: vec!["podman".into(), "compose".into()],
        };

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
