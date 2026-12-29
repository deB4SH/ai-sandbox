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

/// Return a user-modified legacy Dockerfile, if one exists.
///
/// The old generated file is intentionally not treated as a customization:
/// exact matches migrate to Git-backed scaffolds, while edited files remain a
/// local build fallback. Existing files are never overwritten or removed.
pub fn custom_dockerfile(project_dir: &Path) -> Result<Option<PathBuf>> {
    let path = project_dir.join(SANDBOX_DIR).join(DOCKERFILE_NAME);
    if !path.is_file() {
        return Ok(None);
    }
    let content =
        fs::read_to_string(&path).with_context(|| format!("failed to read {}", path.display()))?;
    if content == EMBEDDED_DOCKERFILE {
        Ok(None)
    } else {
        Ok(Some(path))
    }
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

/// Report the old compose artifact without changing user files.
pub fn note_legacy_compose(project_dir: &Path) {
    if project_dir
        .join(SANDBOX_DIR)
        .join(LEGACY_COMPOSE_FILE)
        .exists()
    {
        eprintln!(
            "ai-sandbox: note: {}/{} is a leftover from an older version and is no \
             longer used — safe to delete",
            SANDBOX_DIR, LEGACY_COMPOSE_FILE
        );
    }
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
    fn custom_dockerfile_distinguishes_legacy_generated_file() {
        let dir = TempDir::new().expect("tempdir");
        let dockerfile = dir.path().join(SANDBOX_DIR).join(DOCKERFILE_NAME);
        fs::create_dir_all(dockerfile.parent().expect("parent")).expect("mkdir");
        fs::write(&dockerfile, EMBEDDED_DOCKERFILE).expect("write legacy");
        assert_eq!(custom_dockerfile(dir.path()).expect("check"), None);

        fs::write(&dockerfile, "# my custom edit\n").expect("rewrite");
        assert_eq!(
            custom_dockerfile(dir.path()).expect("check"),
            Some(dockerfile)
        );
    }

    #[test]
    fn missing_or_unmodified_dockerfile_is_not_custom() {
        let dir = TempDir::new().expect("tempdir");
        assert_eq!(custom_dockerfile(dir.path()).expect("check"), None);
    }
}
