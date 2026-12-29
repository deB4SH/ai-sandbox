use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command as ProcessCommand;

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
    let mut command = Command::cargo_bin("ai-sandbox").expect("binary built");
    // Keep unrelated CLI tests isolated from the network and real Git cache.
    // Tests for Git scaffolds explicitly remove this override.
    command.env("AI_SANDBOX_IMAGE", "test.invalid/default:latest");
    command
}

fn use_custom_dockerfile(proj: &TempDir) {
    fs::create_dir_all(proj.path().join(".ai-sandbox")).expect("mkdir");
    fs::write(
        proj.path().join(".ai-sandbox/Dockerfile"),
        "FROM scratch\n# custom test\n",
    )
    .expect("write custom Dockerfile");
}

fn git(dir: &Path, args: &[&str]) {
    let output = ProcessCommand::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn make_scaffold_repo() -> TempDir {
    let repo = TempDir::new().expect("tempdir");
    fs::create_dir_all(repo.path().join("generic")).expect("mkdir flavor");
    fs::create_dir_all(repo.path().join("generic-litellm")).expect("mkdir flavor");
    fs::write(
        repo.path().join("index.yaml"),
        "schema: 1\nfolders:\n  generic:\n    sha: \"old-sha\"\n    files: 1\n  generic-litellm:\n    sha: \"other-sha\"\n    files: 1\n",
    )
    .expect("write index");
    fs::write(repo.path().join("generic/Dockerfile"), "FROM scratch\n").expect("write Dockerfile");
    fs::write(
        repo.path().join("generic-litellm/Dockerfile"),
        "FROM scratch\n",
    )
    .expect("write Dockerfile");
    git(repo.path(), &["init", "-b", "development"]);
    git(repo.path(), &["add", "."]);
    git(
        repo.path(),
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "initial",
        ],
    );
    repo
}

fn test_path(bin: &Path) -> String {
    format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    )
}

fn stdout_of(assert: std::process::Output) -> String {
    String::from_utf8_lossy(&assert.stdout).into_owned()
}

fn stderr_of(assert: std::process::Output) -> String {
    String::from_utf8_lossy(&assert.stderr).into_owned()
}

fn order_of(stdout: &str, first: &str, second: &str) -> bool {
    match (stdout.find(first), stdout.find(second)) {
        (Some(a), Some(b)) => a < b,
        _ => false,
    }
}

#[test]
fn help_lists_subcommands_and_flags() {
    let out = ai_sandbox().arg("--help").output().expect("run");
    assert!(out.status.success());
    let help = stdout_of(out);
    for expected in [
        "up",
        "build",
        "shell",
        "run",
        "completion",
        "--engine",
        "--dry-run",
        "--project-dir",
        "--image",
        "--scaffold-repo",
        "--flavor",
        "--list-flavors",
        "--secrets-file",
        "--enable-pi-host-mount",
    ] {
        assert!(help.contains(expected), "help missing {expected}:\n{help}");
    }
    // The compose-stack lifecycle commands are gone: the sandbox is ephemeral.
    for gone in ["down", "logs"] {
        assert!(!help.contains(gone), "help still lists {gone}:\n{help}");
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
fn dry_run_up_uses_custom_dockerfile_and_prints_run_command() {
    let proj = TempDir::new().expect("tempdir");
    let home = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub(bin.path(), "podman", "exit 0");
    use_custom_dockerfile(&proj);

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .env("HOME", home.path())
        .env_remove("AI_SANDBOX_IMAGE")
        .args(["up", "--dry-run"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out.clone());
    // Ephemeral, interactive container driven through the engine directly.
    assert!(stdout.contains("podman run --rm -it"), "stdout:\n{stdout}");
    assert!(stdout.contains("--user"), "stdout:\n{stdout}");
    assert!(
        stdout.contains(&format!("{}:/workspace:z", proj.path().display())),
        "project mount missing:\n{stdout}"
    );
    // The host's ~/.pi must NOT be mounted: it would shadow the pi
    // extensions baked into the image (e.g. the litellm provider).
    assert!(
        !stdout.contains(".pi:/home/worker/.pi"),
        "host ~/.pi mount shadows image extensions:\n{stdout}"
    );
    assert!(stdout.contains("-w /workspace"), "stdout:\n{stdout}");
    assert!(stdout.contains("TERM="), "TERM not forwarded:\n{stdout}");
    assert!(
        stdout.contains("localhost/ai-sandbox:"),
        "default image tag missing:\n{stdout}"
    );

    // A modified legacy Dockerfile remains a local build fallback and is
    // never overwritten by the Git-backed implementation.
    let dockerfile_path = proj.path().join(".ai-sandbox/Dockerfile");
    assert!(dockerfile_path.is_file(), "custom Dockerfile missing");
    assert!(
        !proj.path().join(".ai-sandbox/compose.yaml").exists(),
        "compose.yaml should no longer be scaffolded"
    );
    let dockerfile = fs::read_to_string(&dockerfile_path).expect("read Dockerfile");
    assert_eq!(dockerfile, "FROM scratch\n# custom test\n");
}

#[test]
fn dry_run_never_overwrites_customized_scaffold() {
    let proj = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub(bin.path(), "podman", "exit 0");
    use_custom_dockerfile(&proj);

    let args = ["up", "--dry-run"];
    let first = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .env_remove("AI_SANDBOX_IMAGE")
        .args(args)
        .output()
        .expect("run");
    assert!(first.status.success(), "{}", stderr_of(first));

    let dockerfile_path = proj.path().join(".ai-sandbox/Dockerfile");
    fs::write(&dockerfile_path, "# my custom edit\n").expect("modify");

    let second = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .env_remove("AI_SANDBOX_IMAGE")
        .args(args)
        .output()
        .expect("rerun");
    assert!(second.status.success(), "{}", stderr_of(second));
    assert_eq!(
        fs::read_to_string(&dockerfile_path).expect("read"),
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
    let stdout = stdout_of(out.clone());
    assert!(stdout.contains("docker run"), "stdout:\n{stdout}");
    assert!(
        stdout.contains("ai-sandbox: engine: docker"),
        "engine detection not logged:\n{stdout}"
    );
}

#[test]
fn engine_detection_is_logged_to_stdout() {
    let proj = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub(
        bin.path(),
        "podman",
        "if [ \"$1\" = \"--version\" ]; then echo \"podman version 9.9.9\"; exit 0; fi\nexit 0",
    );

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .args(["up", "--dry-run"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out);
    assert!(
        stdout.contains("ai-sandbox: engine: podman"),
        "engine not logged:\n{stdout}"
    );
    assert!(
        stdout.contains("podman version 9.9.9"),
        "engine version not logged:\n{stdout}"
    );
    // No compose backend or socket machinery remains.
    assert!(
        !stdout.contains("compose backend") && !stdout.contains("runtime socket"),
        "legacy detection lines still logged:\n{stdout}"
    );
}

#[test]
fn no_engine_errors_with_guidance() {
    let proj = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    // Empty stub dir: neither podman nor docker on PATH.

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .args(["up", "--dry-run"])
        .output()
        .expect("run");
    assert!(!out.status.success(), "expected failure");
    let stderr = stderr_of(out);
    assert!(
        stderr.contains("no container engine found on PATH"),
        "stderr:\n{stderr}"
    );
    // Fail fast: no scaffold should be written when no engine exists.
    assert!(
        !proj.path().join(".ai-sandbox").exists(),
        "scaffold created despite engine failure"
    );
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

/// Stub engine where local image lookups fail (nothing pulled/built yet),
/// while every other subcommand succeeds.
fn stub_engine_image_missing(dir: &Path) {
    stub(
        dir,
        "podman",
        "if [ \"$1\" = image ]; then exit 1; fi\nexit 0",
    );
}

#[test]
fn list_flavors_uses_configured_repository_without_engine() {
    let repo = make_scaffold_repo();
    let proj = TempDir::new().expect("tempdir");
    let home = TempDir::new().expect("tempdir");
    let cache = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub(
        bin.path(),
        "docker",
        "echo engine should not run >&2\nexit 97",
    );
    fs::create_dir_all(proj.path().join(".ai-sandbox")).expect("mkdir");
    let config_path = proj.path().join(".ai-sandbox/config.toml");
    fs::write(
        &config_path,
        format!("[scaffold]\nrepository = \"{}\"\n", repo.path().display()),
    )
    .expect("write config");

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", test_path(bin.path()))
        .env("HOME", home.path())
        .env("XDG_CACHE_HOME", cache.path())
        .env_remove("AI_SANDBOX_IMAGE")
        .args(["--engine", "docker", "--list-flavors"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out.clone()));
    assert_eq!(stdout_of(out), "generic\ngeneric-litellm\n");

    // An explicit repository override wins over the project configuration.
    fs::write(
        &config_path,
        "[scaffold]\nrepository = \"/missing/scaffold-registry\"\n",
    )
    .expect("write invalid config");
    let repository = repo.path().to_string_lossy().into_owned();
    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", test_path(bin.path()))
        .env("HOME", home.path())
        .env("XDG_CACHE_HOME", cache.path())
        .env_remove("AI_SANDBOX_IMAGE")
        .args([
            "--scaffold-repo",
            repository.as_str(),
            "--engine",
            "docker",
            "--list-flavors",
        ])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out.clone()));
    assert_eq!(stdout_of(out), "generic\ngeneric-litellm\n");
}

#[test]
fn git_scaffold_builds_selected_flavor() {
    let repo = make_scaffold_repo();
    let proj = TempDir::new().expect("tempdir");
    let home = TempDir::new().expect("tempdir");
    let cache = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub(
        bin.path(),
        "podman",
        "if [ \"$1\" = image ]; then exit 1; fi\nif [ \"$1\" = info ]; then echo false; fi\nexit 0",
    );
    let repository = repo.path().to_string_lossy().into_owned();

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", test_path(bin.path()))
        .env("HOME", home.path())
        .env("XDG_CACHE_HOME", cache.path())
        .env_remove("AI_SANDBOX_IMAGE")
        .args([
            "--scaffold-repo",
            &repository,
            "--flavor",
            "generic",
            "up",
            "--dry-run",
        ])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out);
    assert!(stdout.contains("podman build"), "stdout:\n{stdout}");
    assert!(stdout.contains("/generic/Dockerfile"), "stdout:\n{stdout}");
    assert!(
        order_of(&stdout, "podman build", "podman run"),
        "stdout:\n{stdout}"
    );
    assert!(
        !proj.path().join(".ai-sandbox/Dockerfile").exists(),
        "Git mode must not generate a legacy Dockerfile"
    );
}

#[test]
fn project_scaffold_config_selects_repository() {
    let repo = make_scaffold_repo();
    let proj = TempDir::new().expect("tempdir");
    let home = TempDir::new().expect("tempdir");
    let cache = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub(bin.path(), "podman", "exit 0");
    fs::create_dir_all(proj.path().join(".ai-sandbox")).expect("mkdir");
    fs::write(
        proj.path().join(".ai-sandbox/config.toml"),
        format!("[scaffold]\nrepository = \"{}\"\n", repo.path().display()),
    )
    .expect("write config");

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", test_path(bin.path()))
        .env("HOME", home.path())
        .env("XDG_CACHE_HOME", cache.path())
        .env_remove("AI_SANDBOX_IMAGE")
        .args(["--flavor", "generic", "build", "--dry-run"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    assert!(stdout_of(out).contains("/generic/Dockerfile"));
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
    let stdout = stdout_of(out.clone());
    assert!(
        order_of(&stdout, "pull", "run"),
        "expected pull before run:\n{stdout}"
    );
    assert!(
        !stdout.contains("build"),
        "unexpected local build:\n{stdout}"
    );
    assert!(
        !proj.path().join(".ai-sandbox/Dockerfile").exists(),
        "explicit image must bypass scaffold generation"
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
    let stdout = stdout_of(out.clone());
    assert!(
        order_of(&stdout, "pull", "run"),
        "expected pull before run:\n{stdout}"
    );
}

#[test]
fn local_dockerfile_builds_when_missing() {
    let proj = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub_engine_image_missing(bin.path());
    use_custom_dockerfile(&proj);

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .env_remove("AI_SANDBOX_IMAGE")
        .args(["up", "--dry-run"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out.clone());
    assert!(
        order_of(&stdout, "build", "run"),
        "expected build before run:\n{stdout}"
    );
    assert!(
        stdout.contains("-f .ai-sandbox/Dockerfile"),
        "build not using scaffolded Dockerfile:\n{stdout}"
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
    let stdout = stdout_of(out.clone());
    assert!(!stdout.contains("build"), "unexpected build:\n{stdout}");
    assert!(!stdout.contains("pull"), "unexpected pull:\n{stdout}");
    assert!(stdout.contains("run"), "stdout:\n{stdout}");
}

#[test]
fn build_subcommand_uses_custom_dockerfile() {
    let proj = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub(bin.path(), "podman", "exit 0");
    use_custom_dockerfile(&proj);

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .env_remove("AI_SANDBOX_IMAGE")
        .args(["build", "--no-cache", "--dry-run"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out.clone());
    assert!(
        stdout.contains("podman build --no-cache -t localhost/ai-sandbox:"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("-f .ai-sandbox/Dockerfile .ai-sandbox"),
        "stdout:\n{stdout}"
    );
}

#[test]
fn explicit_image_up_build_uses_existing_local_dockerfile() {
    let proj = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub_engine_image_missing(bin.path());
    use_custom_dockerfile(&proj);

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .args([
            "up",
            "--build",
            "--dry-run",
            "--image",
            "example.test/custom:latest",
        ])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out);
    assert!(
        order_of(&stdout, "podman build", "podman run"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("-t example.test/custom:latest"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("-f .ai-sandbox/Dockerfile .ai-sandbox"),
        "stdout:\n{stdout}"
    );
    assert!(!stdout.contains("pull"), "stdout:\n{stdout}");
}

/// Stub podman that reports rootless-ness via `podman info`, confirms the
/// image is present, and echoes the argv of any `run` invocation.
fn uid_gid_stub(dir: &Path, rootless: bool) {
    let info = if rootless { "true" } else { "false" };
    stub(
        dir,
        "podman",
        &format!(
            "case \"$1\" in\n  info) echo {info} ;;\n  image) exit 0 ;;\n  *) echo \"RUN-ARGS: $*\" ;;\nesac\nexit 0"
        ),
    );
}

#[test]
fn rootless_podman_maps_host_user_to_image_worker() {
    // Rootless podman: a keep-id userns mapping pins the host user to the
    // image's worker uid/gid, so the container runs as the image intends and
    // bind-mounted files stay owned by the host user.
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
    let stdout = stdout_of(out.clone());
    assert!(
        stdout.contains("--userns keep-id:uid=1001,gid=1001"),
        "keep-id mapping missing:\n{stdout}"
    );
    // Ephemeral + attached: the session's TTY is the container's.
    assert!(
        stdout.contains("RUN-ARGS: run --rm -it"),
        "not an ephemeral attached run:\n{stdout}"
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
    let stdout = stdout_of(out.clone());
    assert!(
        stdout.contains(&format!("--user {uid}:{gid}")),
        "host uid/gid not used:\n{stdout}"
    );
}

#[test]
fn user_set_sandbox_uid_gid_wins() {
    // The documented escape hatch must actually work: a user-exported
    // SANDBOX_UID/SANDBOX_GID pair overrides the automatic choice — even
    // under rootless podman, where it replaces the keep-id mapping.
    let proj = TempDir::new().expect("tempdir");
    let home = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    uid_gid_stub(bin.path(), true); // would use keep-id by default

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
    let stdout = stdout_of(out.clone());
    assert!(
        stdout.contains("--user 4242:4343"),
        "user override ignored:\n{stdout}"
    );
    assert!(
        !stdout.contains("keep-id"),
        "keep-id used despite explicit override:\n{stdout}"
    );
}

#[test]
fn shell_runs_ephemeral_container_with_bash() {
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
    let stdout = stdout_of(out.clone());
    assert!(stdout.contains("podman run --rm -it"), "stdout:\n{stdout}");
    assert!(
        stdout.contains("--entrypoint bash"),
        "shell did not override the pi entrypoint:\n{stdout}"
    );
}

#[test]
fn run_replaces_entrypoint_for_one_shot_commands() {
    let proj = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub(bin.path(), "podman", "exit 0");

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .args(["run", "--dry-run", "--", "printenv", "FOO"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out.clone());
    assert!(
        stdout.contains("--entrypoint printenv"),
        "entrypoint not replaced:\n{stdout}"
    );
    assert!(
        order_of(&stdout, "printenv", "FOO"),
        "command order wrong:\n{stdout}"
    );
    assert!(
        !stdout.split_whitespace().any(|token| token == "--"),
        "separator leaked into command:\n{stdout}"
    );
}

/// Write a secrets file and return its path inside `dir`.
fn secrets_file(dir: &Path, name: &str, content: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    fs::write(&path, content).expect("write secrets file");
    path
}

/// Stub podman that, on any `run` call, echoes one environment variable and
/// the full argv it received.
fn env_echo_stub(dir: &Path, var: &str) {
    let body = format!(
        "case \"$1\" in\n  info) echo false ;;\n  image) exit 0 ;;\n  run)\n    echo \"SEEN=${{{var}:-unset}}\"\n    echo \"RUN-ARGS: $*\"\n    ;;\nesac\nexit 0"
    );
    stub(dir, "podman", &body);
}

#[test]
fn secrets_file_forwarded_to_container_without_touching_disk() {
    let proj = TempDir::new().expect("tempdir");
    let home = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    env_echo_stub(bin.path(), "MY_SECRET");
    let secrets = secrets_file(
        proj.path(),
        "secrets.env",
        "# grant\nMY_SECRET=s3cr3t-value\n",
    );

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .env("HOME", home.path())
        .args(["--secrets-file"])
        .arg(&secrets)
        .args(["up"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out.clone());
    // The engine child resolved the value from its environment...
    assert!(
        stdout.contains("SEEN=s3cr3t-value"),
        "value not forwarded:\n{stdout}"
    );
    // ...via the name-only `-e NAME` form (never `NAME=value` in argv)...
    assert!(
        stdout.contains("-e MY_SECRET") && !stdout.contains("MY_SECRET=s3cr3t"),
        "value leaked into argv:\n{stdout}"
    );
    // ...and the raw value appears exactly once in all output.
    assert_eq!(
        stdout.matches("s3cr3t-value").count(),
        1,
        "raw value leaked somewhere:\n{stdout}"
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
    let stderr = stderr_of(out.clone());
    assert!(
        stderr.contains("MY_SECRET") && stderr.contains("ANOTHER"),
        "names not announced:\n{stderr}"
    );
    let all = format!("{}{stderr}", stdout_of(out));
    assert!(
        !all.contains("s3cr3t-value") && !all.contains("also-secret"),
        "values leaked into dry-run output:\n{all}"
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
    env_echo_stub(bin.path(), "LITELLM_API_KEY");
    // LITELLM_* is in the default allowlist, so the host env var would
    // normally be forwarded; the secrets file is the more specific source.
    let secrets = secrets_file(proj.path(), "secrets.env", "LITELLM_API_KEY=file-value\n");

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .env("HOME", home.path())
        .env("LITELLM_API_KEY", "host-value")
        .args(["--secrets-file"])
        .arg(&secrets)
        .args(["up"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out.clone());
    assert!(
        stdout.contains("SEEN=file-value"),
        "secrets file did not win:\n{stdout}"
    );
    assert_eq!(
        stdout.matches("-e LITELLM_API_KEY").count(),
        1,
        "duplicate forward entry:\n{stdout}"
    );
}
fn sandbox_setup() -> (TempDir, TempDir, TempDir) {
    let proj = TempDir::new().expect("tempdir");
    let home = TempDir::new().expect("tempdir");
    let bin = TempDir::new().expect("tempdir");
    stub(bin.path(), "podman", "exit 0");
    (proj, home, bin)
}

#[test]
fn enable_pi_host_mount_flag_mounts_existing_agent_dirs_only() {
    let (proj, home, bin) = sandbox_setup();
    fs::create_dir_all(home.path().join(".pi/agent/extensions")).expect("mkdir");
    // sessions and themes deliberately absent -> skipped silently.

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .env("HOME", home.path())
        .args([
            "--enable-pi-host-mount",
            "sessions,extensions,themes",
            "up",
            "--dry-run",
        ])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out.clone());
    assert!(
        stdout.contains(&format!(
            "-v {}/.pi/agent/extensions:/home/worker/.pi/agent/extensions:z",
            home.path().display()
        )),
        "extensions mount missing:\n{stdout}"
    );
    assert!(
        !stdout.contains("/home/worker/.pi/agent/sessions")
            && !stdout.contains("/home/worker/.pi/agent/themes"),
        "missing names should be skipped:\n{stdout}"
    );
    assert!(
        !stdout.contains(".pi:/home/worker/.pi:z"),
        ".pi root must never be mounted:\n{stdout}"
    );
    let stderr = stderr_of(out);
    assert!(
        stderr.contains("mounting host pi directories"),
        "dry-run note missing:\n{stderr}"
    );
}

#[test]
fn no_pi_mounts_by_default_even_when_host_pi_exists() {
    let (proj, home, bin) = sandbox_setup();
    fs::create_dir_all(home.path().join(".pi/agent/extensions")).expect("mkdir");

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .env("HOME", home.path())
        .args(["up", "--dry-run"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out.clone());
    assert!(
        !stdout.contains("/home/worker/.pi"),
        "pi mounts must be off by default:\n{stdout}"
    );
}

#[test]
fn config_host_mount_enables_pi_mounts_without_flag() {
    let (proj, home, bin) = sandbox_setup();
    fs::create_dir_all(home.path().join(".pi/agent/sessions")).expect("mkdir");
    fs::create_dir_all(proj.path().join(".ai-sandbox")).expect("mkdir");
    fs::write(
        proj.path().join(".ai-sandbox/config.toml"),
        "[pi]\nhost_mount = [\"sessions\", \"extensions\"]\n",
    )
    .expect("write config");

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .env("HOME", home.path())
        .args(["up", "--dry-run"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out.clone());
    assert!(
        stdout.contains(&format!(
            "-v {}/.pi/agent/sessions:/home/worker/.pi/agent/sessions:z",
            home.path().display()
        )),
        "config should enable the mount:\n{stdout}"
    );
    assert!(
        !stdout.contains("/home/worker/.pi/agent/extensions"),
        "absent name should be skipped:\n{stdout}"
    );
}

#[test]
fn flag_overrides_config_host_mount() {
    let (proj, home, bin) = sandbox_setup();
    fs::create_dir_all(home.path().join(".pi/agent/themes")).expect("mkdir");
    fs::create_dir_all(home.path().join(".pi/agent/sessions")).expect("mkdir");
    fs::create_dir_all(proj.path().join(".ai-sandbox")).expect("mkdir");
    fs::write(
        proj.path().join(".ai-sandbox/config.toml"),
        "[pi]\nhost_mount = [\"sessions\"]\n",
    )
    .expect("write config");

    let out = ai_sandbox()
        .current_dir(proj.path())
        .env("PATH", bin.path())
        .env("HOME", home.path())
        .args(["--enable-pi-host-mount", "themes", "up", "--dry-run"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", stderr_of(out));
    let stdout = stdout_of(out.clone());
    assert!(
        stdout.contains(&format!(
            "-v {}/.pi/agent/themes:/home/worker/.pi/agent/themes:z",
            home.path().display()
        )),
        "flag list should mount themes:\n{stdout}"
    );
    assert!(
        !stdout.contains("/home/worker/.pi/agent/sessions"),
        "non-empty flag replaces the config list:\n{stdout}"
    );
}
