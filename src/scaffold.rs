use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

pub const SANDBOX_DIR: &str = ".ai-sandbox";
pub const DOCKERFILE_NAME: &str = "Dockerfile";
/// Legacy scaffold artifact: older ai-sandbox versions generated a compose
/// stack; the current design drives the engine directly, so a leftover
/// compose.yaml is reported as removable but never touched.
pub const LEGACY_COMPOSE_FILE: &str = "compose.yaml";

/// The pi-mage sandbox Dockerfile, vendored under `assets/` with provenance.
pub const EMBEDDED_DOCKERFILE: &str = include_str!("../assets/pi-mage.Dockerfile");

/// Files ai-sandbox generates inside `.ai-sandbox/`. Existing files are never
/// overwritten, so users may customize or replace them freely.
pub struct ScaffoldReport {
    pub created: Vec<PathBuf>,
}

/// Slugify a project directory name for image naming.
///
/// Keeps ASCII alphanumerics, maps everything else to `-`, collapses runs,
/// trims edges, and falls back to `sandbox` when nothing remains.
pub fn slug(dir: &Path) -> String {
    let raw = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut out = String::new();
    let mut pending_dash = true; // also collapses leading separators
    for ch in raw.chars().flat_map(char::to_lowercase) {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            pending_dash = false;
        } else if !pending_dash {
            out.push('-');
            pending_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        out.push_str("sandbox");
    }
    out
}

/// Ensure `.ai-sandbox/Dockerfile` exists.
///
/// Never overwrites: any pre-existing file (including user edits) is kept.
/// A leftover `compose.yaml` from older versions is flagged as removable —
/// the sandbox no longer uses compose — but is never deleted.
pub fn ensure(project_dir: &Path) -> Result<ScaffoldReport> {
    let dir = project_dir.join(SANDBOX_DIR);
    let dockerfile = dir.join(DOCKERFILE_NAME);

    fs::create_dir_all(&dir).with_context(|| format!("failed to create {}", dir.display()))?;

    let mut created = Vec::new();
    if !dockerfile.exists() {
        fs::write(&dockerfile, EMBEDDED_DOCKERFILE)
            .with_context(|| format!("failed to write {}", dockerfile.display()))?;
        created.push(dockerfile);
    }
    if dir.join(LEGACY_COMPOSE_FILE).exists() {
        eprintln!(
            "ai-sandbox: note: {}/{} is a leftover from an older version and is no \
             longer used — safe to delete",
            SANDBOX_DIR,
            LEGACY_COMPOSE_FILE
        );
    }
    Ok(ScaffoldReport { created })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn slug_sanitizes() {
        assert_eq!(slug(Path::new("/home/worker/My Project")), "my-project");
        assert_eq!(slug(Path::new("/tmp/.config")), "config");
        assert_eq!(slug(Path::new("/tmp/a__b--c")), "a-b-c");
        assert_eq!(slug(Path::new("/tmp/###")), "sandbox");
        assert_eq!(slug(Path::new("/")), "sandbox"); // no file_name component
    }

    #[test]
    fn ensure_creates_then_preserves() {
        let dir = TempDir::new().expect("tempdir");
        let report = ensure(dir.path()).expect("ensure");
        assert_eq!(report.created.len(), 1);
        let dockerfile = dir.path().join(SANDBOX_DIR).join(DOCKERFILE_NAME);
        assert!(dockerfile.exists());
        let content = fs::read_to_string(&dockerfile).expect("read");
        assert!(content.contains("ENTRYPOINT [\"pi\"]"));

        // User edit must survive a second run.
        fs::write(&dockerfile, "# my custom edit\n").expect("rewrite");
        let report2 = ensure(dir.path()).expect("ensure again");
        assert!(report2.created.is_empty());
        assert_eq!(
            fs::read_to_string(&dockerfile).expect("read"),
            "# my custom edit\n"
        );
    }

    #[test]
    fn ensure_does_not_create_compose_file() {
        let dir = TempDir::new().expect("tempdir");
        ensure(dir.path()).expect("ensure");
        assert!(
            !dir
                .path()
                .join(SANDBOX_DIR)
                .join(LEGACY_COMPOSE_FILE)
                .exists(),
            "compose.yaml should no longer be scaffolded"
        );
    }
}