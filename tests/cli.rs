use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use assert_cmd::Command;
use tempfile::TempDir;

fn stub(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write stub");
    let mut perms = fs::metadata(&path).expect("metadata").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).expect("chmod stub");
}

fn ai_sandbox() -> Command {
    // Deterministic regardless of the ambient environment: the preflight
    // check inspects DOCKER_HOST.
    let mut cmd = Command::cargo_bin("ai-sandbox").expect("binary built");
    cmd.env_remove("DOCKER_HOST");
    cmd
}

fn stdout_of(assert: std::process::Output) -> String {
    String::from_utf8_lossy(&assert.stdout).into_owned()
}

fn stderr_of(assert: std::process::Output) -> String {
    String::from_utf8_lossy(&assert.stderr).into_owned()
}

#[test]
fn help_lists_subcommands_and_flags() {
    let out = ai_sandbox().arg("--help").output().expect("run");
    assert!(out.status.success());
    let help = stdout_of(out);
    for expected in [
        "up",
        "build",
        "down",
        "shell",
        "exec",
        "run",
        "logs",
        "completion",
        "--engine",
        "--dry-run",
        "--project-dir",
        "--image",
        "--secrets-file",
    ] {
        assert!(help.contains(expected), "help missing {expected}:\n{help}");
    }
}

#[test]
fn completion_emits_scripts_without_engine() {
    // Completion short-circuits before engine detection: works with an empty dir.
    let dir = TempDir::new().expect("tempdir");
    let bash = ai_sandbox()
        .current_dir(dir.path())
        .args(["completion", "bash"])
        .output()
        .expect("run");
    assert!(bash.status.success(), "{}", stderr_of(bash));
    let bash = stdout_of(bash);
    assert!(
        bash.contains("_ai__sandbox"),
        "bash completion missing function:\n{bash}"
    );
    assert!(
        bash.contains("complete -F _ai__sandbox"),
        "bash completion missing complete call"
    );

    let zsh = ai_sandbox()
        .current_dir(dir.path())
        .args(["completion", "zsh"])
        .output()
        .expect("run");
    assert!(zsh.status.success());
    let zsh = stdout_of(zsh);
    assert!(
        zsh.contains("#compdef"),
        "zsh completion missing compdef:\n{zsh}"
    );
}

#[test]
fn dry_run_up_scaffolds_and_prints_command() {
    let proj = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub(bin.path(), "podman", "exit 0");

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .args(["up", "--dry-run"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out);
    assert!(stdout.contains("podman compose"), "stdout:\n{stdout}");
    assert!(
        stdout.contains("-f .ai-sandbox/compose.yaml"),
        "stdout:\n{stdout}"
    );
    assert!(stdout.contains("up"), "stdout:\n{stdout}");

    // Scaffold was generated.
    let compose_path = proj.path().join(".ai-sandbox/compose.yaml");
    let dockerfile_path = proj.path().join(".ai-sandbox/Dockerfile");
    assert!(compose_path.is_file(), "compose.yaml not scaffolded");
    assert!(dockerfile_path.is_file(), "Dockerfile not scaffolded");
    let compose = fs::read_to_string(&compose_path).expect("read compose");
    assert!(compose.contains("localhost/ai-sandbox:"), "{compose}");
    assert!(compose.contains("- ../:/workspace:z"), "{compose}");
    let dockerfile = fs::read_to_string(&dockerfile_path).expect("read Dockerfile");
    assert!(dockerfile.contains("ENTRYPOINT [\"pi\"]"), "{dockerfile}");
    assert!(
        dockerfile.contains("deB4SH/pi-mage"),
        "provenance header missing"
    );
}

#[test]
fn dry_run_never_overwrites_customized_scaffold() {
    let proj = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub(bin.path(), "podman", "exit 0");

    let args = ["up", "--dry-run"];
    let first = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .args(args)
        .output()
        .expect("run");
    assert!(first.status.success(), "{}", stderr_of(first));

    let compose_path = proj.path().join(".ai-sandbox/compose.yaml");
    fs::write(&compose_path, "# my custom edit\n").expect("modify");

    let second = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .args(args)
        .output()
        .expect("rerun");
    assert!(second.status.success(), "{}", stderr_of(second));
    assert_eq!(
        fs::read_to_string(&compose_path).expect("read"),
        "# my custom edit\n",
        "scaffold overwrote user customization"
    );
    assert!(
        !stderr_of(second).contains("created"),
        "rerun reported scaffold creation"
    );
}

#[test]
fn engine_auto_falls_back_to_docker() {
    let proj = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub(bin.path(), "docker", "exit 0");

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .args(["up", "--dry-run"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out);
    assert!(stdout.contains("docker compose"), "stdout:\n{stdout}");
}

#[test]
fn explicit_missing_engine_errors() {
    let proj = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub(bin.path(), "podman", "exit 0");

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .args(["--engine", "docker", "up", "--dry-run"])
        .output()
        .expect("run");
    assert!(!out.status.success(), "expected failure");
    let stderr = stderr_of(out);
    assert!(stderr.contains("docker not found"), "stderr:\n{stderr}");
}

#[test]
fn exec_forwards_command_after_separator() {
    let proj = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub(bin.path(), "podman", "exit 0");

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .args(["exec", "--dry-run", "--", "printenv", "FOO"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out);
    assert!(
        stdout.contains("exec -T sandbox printenv FOO"),
        "stdout:\n{stdout}"
    );
    assert!(
        !stdout.contains("--"),
        "separator leaked into command:\n{stdout}"
    );
}

/// Stub engine where local image lookups fail (nothing pulled/built yet),
/// while every other subcommand succeeds.
fn stub_engine_image_missing(dir: &Path) {
    stub(
        dir,
        "podman",
        "if [ \"$1\" = image ]; then exit 1; fi\nexit 0",
    );
}

fn order_of(stdout: &str, first: &str, second: &str) -> bool {
    match (stdout.find(first), stdout.find(second)) {
        (Some(a), Some(b)) => a < b,
        _ => false,
    }
}

#[test]
fn custom_image_flag_pulls_when_not_local() {
    let proj = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub_engine_image_missing(bin.path());

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .args([
            "up",
            "--dry-run",
            "--image",
            "rm.macslabs.de/containerimages/pi-mage:0.1.3",
        ])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out);
    assert!(
        order_of(&stdout, "pull", "up"),
        "expected pull before up:\n{stdout}"
    );
    assert!(
        !stdout.contains("build"),
        "unexpected local build:\n{stdout}"
    );
}

#[test]
fn image_env_var_pulls_when_not_local() {
    let proj = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub_engine_image_missing(bin.path());

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .env(
            "AI_SANDBOX_IMAGE",
            "rm.macslabs.de/containerimages/pi-mage:0.1.3",
        )
        .args(["up", "--dry-run"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out);
    assert!(
        order_of(&stdout, "pull", "up"),
        "expected pull before up:\n{stdout}"
    );
}

#[test]
fn default_image_builds_when_missing() {
    let proj = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub_engine_image_missing(bin.path());

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .args(["up", "--dry-run"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out);
    assert!(
        order_of(&stdout, "build", "up"),
        "expected build before up:\n{stdout}"
    );
    assert!(
        !stdout.contains("pull"),
        "unexpected pull for default image:\n{stdout}"
    );
}

#[test]
fn custom_image_skips_build_when_present_locally() {
    let proj = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    // Stub where `image exists` succeeds: the custom image is already local.
    stub(bin.path(), "podman", "exit 0");

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .args([
            "up",
            "--dry-run",
            "--image",
            "rm.macslabs.de/containerimages/pi-mage:0.1.3",
        ])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out);
    assert!(!stdout.contains("build"), "unexpected build:\n{stdout}");
    assert!(!stdout.contains("pull"), "unexpected pull:\n{stdout}");
    assert!(stdout.contains("up"), "stdout:\n{stdout}");
}

#[test]
fn docker_host_missing_socket_blocked_with_hint() {
    let proj = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub(bin.path(), "podman", "exit 0");

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .env(
            "DOCKER_HOST",
            "unix:///nonexistent-ai-sandbox-test/podman.sock",
        )
        .args(["up", "--dry-run"])
        .output()
        .expect("run");
    assert!(!out.status.success(), "expected failure");
    let stderr = stderr_of(out);
    assert!(stderr.contains("DOCKER_HOST"), "stderr:\n{stderr}");
    assert!(stderr.contains("podman.socket"), "stderr:\n{stderr}");
    assert!(
        stderr.contains("systemctl --user enable --now podman.socket"),
        "stderr:\n{stderr}"
    );
    // Fail fast: no scaffold should be written when the environment is broken.
    assert!(
        !proj.path().join(".ai-sandbox").exists(),
        "scaffold created despite preflight failure"
    );
}

#[test]
fn without_docker_host_no_false_positive() {
    let proj = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub(bin.path(), "podman", "exit 0");

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .args(["up", "--dry-run"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out);
    assert!(stdout.contains("podman compose"), "stdout:\n{stdout}");
    assert!(
        proj.path().join(".ai-sandbox/compose.yaml").is_file(),
        "scaffold missing"
    );
}

/// Stub podman that reports rootless-ness via `podman info`, reports the
/// container as running for `inspect`, and echoes the SANDBOX_UID/SANDBOX_GID
/// it was started with on any `compose` invocation.
fn uid_gid_stub(dir: &Path, rootless: bool) {
    let info = if rootless { "true" } else { "false" };
    stub(
        dir,
        "podman",
        &format!(
            "case \"$1\" in\n  info) echo {info} ;;\n  inspect) echo running ;;\n  compose) echo \"SANDBOX_UID=$SANDBOX_UID SANDBOX_GID=$SANDBOX_GID\" ;;\n  image) exit 0 ;;\nesac\nexit 0"
        ),
    );
}

#[test]
fn rootless_podman_defaults_container_to_uid_zero() {
    // Rootless podman maps only container uid 0 to the host user; the
    // container must run as 0:0 or bind mounts (e.g. ~/.pi) are unwritable.
    let proj = TempDir::new().expect("tempdir");
    let home = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    uid_gid_stub(bin.path(), true);

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .env("HOME", home.path())
        .args(["up"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out);
    assert!(
        stdout.contains("SANDBOX_UID=0 SANDBOX_GID=0"),
        "stdout:\n{stdout}"
    );
}

#[test]
fn non_rootless_engine_uses_host_uid() {
    let proj = TempDir::new().expect("tempdir");
    let home = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    uid_gid_stub(bin.path(), false);

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .env("HOME", home.path())
        .args(["up"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let uid = unsafe { libc::getuid() };
    let gid = unsafe { libc::getgid() };
    let stdout = stdout_of(out);
    assert!(
        stdout.contains(&format!("SANDBOX_UID={uid} SANDBOX_GID={gid}")),
        "stdout:\n{stdout}"
    );
}

#[test]
fn user_set_sandbox_uid_gid_wins() {
    // The documented escape hatch must actually work: a user-exported
    // SANDBOX_UID/SANDBOX_GID overrides the automatic choice.
    let proj = TempDir::new().expect("tempdir");
    let home = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    uid_gid_stub(bin.path(), true); // would default to 0/0

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .env("HOME", home.path())
        .env("SANDBOX_UID", "4242")
        .env("SANDBOX_GID", "4343")
        .args(["up"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out);
    assert!(
        stdout.contains("SANDBOX_UID=4242 SANDBOX_GID=4343"),
        "stdout:\n{stdout}"
    );
}

#[test]
fn up_starts_detached_then_attaches_natively() {
    // `up` must not rely on the compose backend's attach path: it starts the
    // stack detached and attaches through the engine directly.
    let proj = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub(bin.path(), "podman", "exit 0");

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .args(["up", "--dry-run"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out);
    assert!(stdout.contains("up -d"), "missing detached up:\n{stdout}");
    assert!(
        stdout.contains("podman attach ai-sandbox-"),
        "missing native attach:\n{stdout}"
    );
    assert!(
        order_of(&stdout, "up -d", "podman attach"),
        "expected up -d before attach:\n{stdout}"
    );
}

#[test]
fn up_attaches_after_detached_up_succeeds() {
    // Non-dry-run: compose up -d runs, the container reports running, and the
    // engine-native attach is what the user interacts with.
    let proj = TempDir::new().expect("tempdir");
    let home = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub(
        bin.path(),
        "podman",
        "case \"$1\" in\n  info) echo true ;;\n  inspect) echo running ;;\n  compose) echo COMPOSE-RAN ;;\n  image) exit 0 ;;\n  attach) echo ATTACHED ;;\nesac\nexit 0",
    );

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .env("HOME", home.path())
        .args(["up"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out);
    assert!(stdout.contains("ATTACHED"), "stdout:\n{stdout}");
    assert!(
        order_of(&stdout, "COMPOSE-RAN", "ATTACHED"),
        "expected compose up before attach:\n{stdout}"
    );
}

#[test]
fn shell_starts_stack_and_uses_native_exec() {
    let proj = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub(bin.path(), "podman", "exit 0");

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .args(["shell", "--dry-run"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out);
    assert!(stdout.contains("up -d"), "missing detached up:\n{stdout}");
    assert!(
        stdout.contains("podman exec -it ai-sandbox-") && stdout.contains("bash"),
        "missing native exec:\n{stdout}"
    );
}

#[test]
fn up_reports_early_container_exit_with_logs() {
    // If the entrypoint dies before the container is ready (e.g. a bind-mount
    // permission error), `up` must surface the logs instead of attaching to a
    // dead container or hanging.
    let proj = TempDir::new().expect("tempdir");
    let home = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub(
        bin.path(),
        "podman",
        "case \"$1\" in\n  info) echo true ;;\n  inspect) echo exited ;;\n  compose) echo LOGS-OUTPUT ;;\n  image) exit 0 ;;\nesac\nexit 0",
    );

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .env("HOME", home.path())
        .args(["up"])
        .output()
        .expect("run");
    assert!(!out.status.success(), "expected failure");
    let stderr = stderr_of(out.clone());
    assert!(
        stderr.contains("exited before becoming ready"),
        "stderr:\n{stderr}"
    );
    let stdout = stdout_of(out);
    assert!(
        stdout.contains("LOGS-OUTPUT"),
        "logs not surfaced:\n{stdout}"
    );
    assert!(
        !stdout.contains("ATTACHED"),
        "must not attach to a dead container:\n{stdout}"
    );
}

/// Write a secrets file and return its path inside `dir`.
fn secrets_file(dir: &Path, name: &str, content: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    fs::write(&path, content).expect("write secrets file");
    path
}

/// Stub-dir PATH plus the system tools (cat, …) stubs may exec.
fn system_path_with(stub_dir: &Path) -> String {
    format!("{}:/usr/bin:/bin", stub_dir.display())
}

/// Stub podman that, on any `compose` call, echoes one env var and cats the
/// runtime override file (if passed) so tests can assert what the backend saw.
/// Tests using it must put /usr/bin:/bin on PATH: the stub execs `cat`.
fn compose_probe_stub(dir: &Path, var: &str) {
    stub(
        dir,
        "podman",
        &format!(
            "case \"$1\" in\n  info) echo true ;;\n  inspect) echo running ;;\n  image) exit 0 ;;\n  compose)\n    echo \"SEEN=${var}\"\n    for a in \"$@\"; do\n      case \"$a\" in\n        *env.yaml) cat \"$a\" ;;\n      esac\n    done\n    ;;\n  attach) exit 0 ;;\nesac\nexit 0"
        ),
    );
}

#[test]
fn secrets_file_forwarded_to_container_without_touching_disk() {
    let proj = TempDir::new().expect("tempdir");
    let home = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    compose_probe_stub(bin.path(), "MY_SECRET");
    let secrets = secrets_file(
        proj.path(),
        "secrets.env",
        "# grant\nMY_SECRET=s3cr3t-value\n",
    );

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", system_path_with(bin.path()))
        .env("HOME", home.path())
        .args(["--secrets-file"])
        .arg(&secrets)
        .args(["up"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out);
    // The container received the value through interpolation...
    assert!(
        stdout.contains("SEEN=s3cr3t-value"),
        "value not forwarded:\n{stdout}"
    );
    // ...the override file only references it via ${KEY:-}...
    assert!(
        stdout.contains("MY_SECRET: ${MY_SECRET:-}"),
        "override file missing interpolation:\n{stdout}"
    );
    // ...and the raw value appears exactly once in the output: the stub's
    // echo of the resolved env — never inside the on-disk override YAML.
    assert_eq!(
        stdout.matches("s3cr3t-value").count(),
        1,
        "raw value leaked to disk:\n{stdout}"
    );
}

#[test]
fn secrets_file_names_listed_in_dry_run_without_values() {
    let proj = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub(bin.path(), "podman", "exit 0");
    let secrets = secrets_file(
        proj.path(),
        "secrets.env",
        "MY_SECRET=s3cr3t-value\nANOTHER=also-secret\n",
    );

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .args(["--secrets-file"])
        .arg(&secrets)
        .args(["up", "--dry-run"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stderr = stderr_of(out);
    assert!(
        stderr.contains("MY_SECRET") && stderr.contains("ANOTHER"),
        "names not announced:\n{stderr}"
    );
    assert!(
        !stderr.contains("s3cr3t-value") && !stderr.contains("also-secret"),
        "values leaked into dry-run output:\n{stderr}"
    );
}

#[test]
fn secrets_file_missing_fails_fast_without_scaffold() {
    let proj = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub(bin.path(), "podman", "exit 0");

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .args([
            "--secrets-file",
            "/nonexistent/ai-sandbox-secrets.env",
            "up",
            "--dry-run",
        ])
        .output()
        .expect("run");
    assert!(!out.status.success(), "expected failure");
    let stderr = stderr_of(out);
    assert!(
        stderr.contains("failed to read secrets file"),
        "stderr:\n{stderr}"
    );
    assert!(
        !proj.path().join(".ai-sandbox").exists(),
        "scaffold created despite secrets failure"
    );
}

#[test]
fn secrets_file_invalid_line_reports_line_number() {
    let proj = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub(bin.path(), "podman", "exit 0");
    let secrets = secrets_file(proj.path(), "secrets.env", "OK=1\nthis is broken\n");

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .args(["--secrets-file"])
        .arg(&secrets)
        .args(["up", "--dry-run"])
        .output()
        .expect("run");
    assert!(!out.status.success(), "expected failure");
    let stderr = stderr_of(out);
    assert!(stderr.contains("line 2"), "stderr:\n{stderr}");
    assert!(
        !proj.path().join(".ai-sandbox").exists(),
        "scaffold created despite secrets failure"
    );
}

#[test]
fn secrets_file_env_var_configured_and_flag_precedence() {
    let proj = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub(bin.path(), "podman", "exit 0");
    let flag_file = secrets_file(proj.path(), "flag.env", "FLAG_KEY=from-flag\n");
    let env_file = secrets_file(proj.path(), "envfile.env", "ENV_KEY=from-env\n");

    // Flag wins over AI_SANDBOX_SECRETS_FILE.
    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .env("AI_SANDBOX_SECRETS_FILE", &env_file)
        .args(["--secrets-file"])
        .arg(&flag_file)
        .args(["up", "--dry-run"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stderr = stderr_of(out);
    assert!(stderr.contains("FLAG_KEY"), "flag file ignored:\n{stderr}");
    assert!(
        !stderr.contains("ENV_KEY"),
        "env file took precedence:\n{stderr}"
    );

    // The env var alone configures the file.
    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .env("AI_SANDBOX_SECRETS_FILE", &env_file)
        .args(["up", "--dry-run"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stderr = stderr_of(out);
    assert!(
        stderr.contains("ENV_KEY"),
        "AI_SANDBOX_SECRETS_FILE ignored:\n{stderr}"
    );
}

#[test]
fn secrets_file_wins_over_host_env_on_collision() {
    let proj = TempDir::new().expect("tempdir");
    let home = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    compose_probe_stub(bin.path(), "LITELLM_API_KEY");
    // LITELLM_* is in the default allowlist, so the host env var would
    // normally be forwarded; the secrets file is the more specific source.
    let secrets = secrets_file(proj.path(), "secrets.env", "LITELLM_API_KEY=file-value\n");

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", system_path_with(bin.path()))
        .env("HOME", home.path())
        .env("LITELLM_API_KEY", "host-value")
        .args(["--secrets-file"])
        .arg(&secrets)
        .args(["up"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out);
    assert!(
        stdout.contains("SEEN=file-value"),
        "secrets file did not win:\n{stdout}"
    );
    assert_eq!(
        // One override line for the colliding name (the key appears twice per
        // line: as the YAML key and inside the ${KEY:-} interpolation).
        stdout
            .matches("      LITELLM_API_KEY: ${LITELLM_API_KEY:-}\n")
            .count(),
        1,
        "duplicate override entry:\n{stdout}"
    );
}
