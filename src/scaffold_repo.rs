use std::collections::BTreeMap;
use std::env;
use std::fmt::Write as FmtWrite;
use std::fs;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::scaffold;

/// A selected scaffold flavor and the checkout content used to build it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scaffold {
    pub repository_dir: PathBuf,
    pub flavor_dir: PathBuf,
    pub flavor: String,
    pub sha: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
struct Index {
    schema: u32,
    #[allow(dead_code)]
    generated_at: Option<String>,
    folders: BTreeMap<String, Folder>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
struct Folder {
    sha: String,
    #[allow(dead_code)]
    files: Option<u64>,
}

struct PreparedRepository {
    directory: PathBuf,
    cached: Index,
    fetched: Index,
    remote_ref: String,
}

/// Resolve a repository and flavor using the process's standard input/output.
pub fn resolve(repository: &str, requested_flavor: Option<&str>) -> Result<Scaffold> {
    let cache_root = default_cache_root()?;
    let stdin = io::stdin();
    let stdout = io::stdout();
    let interactive = stdin.is_terminal() && stdout.is_terminal();
    let mut input = stdin.lock();
    let mut output = stdout.lock();
    resolve_with_io(
        repository,
        requested_flavor,
        &cache_root,
        interactive,
        &mut input,
        &mut output,
    )
}

/// List every flavor in the registry's currently fetched index.
///
/// This uses the same cache as image resolution but never fast-forwards the
/// checkout or asks for flavor selection/update confirmation.
pub fn list_flavors(repository: &str) -> Result<Vec<String>> {
    let repository = repository.trim();
    if repository.is_empty() {
        bail!("scaffold repository must not be empty");
    }
    let cache_root = default_cache_root()?;
    let prepared = prepare_repository(repository, &cache_root)?;
    Ok(prepared.fetched.folders.keys().cloned().collect())
}

/// Resolve a repository relative to the project directory when it is a path.
pub fn normalize_repository(repository: &str, project_dir: &Path) -> Result<String> {
    let repository = repository.trim();
    if repository.is_empty() {
        bail!("scaffold repository must not be empty");
    }
    let is_url = repository.contains("://") || repository.starts_with("git@");
    let path = Path::new(repository);
    if is_url || path.is_absolute() {
        return Ok(repository.to_string());
    }
    let path = project_dir.join(path);
    if path.exists() {
        let canonical = path
            .canonicalize()
            .with_context(|| format!("failed to resolve scaffold repository {}", path.display()))?;
        Ok(canonical.to_string_lossy().into_owned())
    } else {
        Ok(path.to_string_lossy().into_owned())
    }
}

/// Construct the content-addressed image reference for a selected flavor.
pub fn image_reference(project_slug: &str, selected: &Scaffold) -> String {
    let project = scaffold::slug(Path::new(project_slug));
    let flavor = scaffold::slug(Path::new(&selected.flavor));
    let sha: String = selected
        .sha
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(12)
        .collect::<String>()
        .to_ascii_lowercase();
    let sha = if sha.is_empty() { "unknown" } else { &sha };
    // Docker image references allow only one tag separator (`:`). Keep the
    // project, flavor, and content SHA in the tag using hyphens instead.
    format!("localhost/ai-sandbox:{project}-{flavor}-{sha}")
}

fn default_cache_root() -> Result<PathBuf> {
    if let Some(xdg) = env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(xdg).join("ai-sandbox/scaffolds"));
    }
    if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(home).join(".cache/ai-sandbox/scaffolds"));
    }
    bail!("could not determine scaffold cache directory; set XDG_CACHE_HOME or HOME")
}

fn cache_directory(repository: &str, cache_root: &Path) -> PathBuf {
    let digest = Sha256::digest(repository.as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        // Writing to a String cannot fail.
        let _ = write!(&mut hex, "{byte:02x}");
    }
    cache_root.join(hex)
}

fn resolve_with_io(
    repository: &str,
    requested_flavor: Option<&str>,
    cache_root: &Path,
    interactive: bool,
    input: &mut dyn BufRead,
    output: &mut dyn Write,
) -> Result<Scaffold> {
    let repository = repository.trim();
    if repository.is_empty() {
        bail!("scaffold repository must not be empty");
    }
    let requested_flavor = requested_flavor.map(str::trim);
    if let Some(name) = requested_flavor {
        if name.is_empty() {
            bail!("scaffold flavor must not be empty");
        }
        validate_flavor(name)?;
    }

    let prepared = prepare_repository(repository, cache_root)?;
    let flavor = choose_flavor(
        requested_flavor,
        &prepared.fetched,
        interactive,
        input,
        output,
    )?;
    let cached_entry = prepared.cached.folders.get(&flavor);
    let fetched_entry = prepared.fetched.folders.get(&flavor);

    if cached_entry.is_none() && fetched_entry.is_none() {
        bail!(
            "scaffold flavor '{flavor}' is not present in index.yaml; available flavors: {}",
            available_flavors(&prepared.fetched)
        );
    }

    let needs_update = match (cached_entry, fetched_entry) {
        (Some(cached), Some(fetched)) => cached.sha != fetched.sha,
        (None, Some(_)) => true,
        // An explicitly requested old flavor can still be used if it was
        // removed from the fetched index but remains in the checkout.
        (Some(_), None) => false,
        (None, None) => unreachable!("missing flavor handled above"),
    };

    let mut updated_checkout = false;
    if needs_update {
        if interactive && confirm_update(&flavor, cached_entry, fetched_entry, input, output)? {
            run_git(&[
                "-C",
                &prepared.directory.to_string_lossy(),
                "merge",
                "--ff-only",
                &prepared.remote_ref,
            ])?;
            updated_checkout = true;
        } else if cached_entry.is_none() {
            bail!(
                "scaffold flavor '{flavor}' is only available in the fetched repository; rerun interactively to update"
            );
        }
    }

    let index = if updated_checkout {
        read_index(&prepared.directory.join("index.yaml"))?
    } else {
        prepared.cached.clone()
    };
    let entry = index.folders.get(&flavor).ok_or_else(|| {
        anyhow::anyhow!("scaffold flavor '{flavor}' is missing from the selected checkout")
    })?;
    make_scaffold(prepared.directory, flavor, entry.sha.clone())
}

fn prepare_repository(repository: &str, cache_root: &Path) -> Result<PreparedRepository> {
    let directory = cache_directory(repository, cache_root);
    let cloned = !directory.exists();
    if cloned {
        if let Some(parent) = directory.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create scaffold cache {}", parent.display()))?;
        }
        run_git(&["clone", "--", repository, &directory.to_string_lossy()])?;
    } else if !directory.join(".git").exists() {
        bail!(
            "scaffold cache {} exists but is not a Git repository",
            directory.display()
        );
    }

    let cached = read_index(&directory.join("index.yaml"))?;
    let remote_ref = if cloned {
        remote_ref(&directory)?
    } else {
        run_git(&[
            "-C",
            &directory.to_string_lossy(),
            "fetch",
            "--prune",
            "origin",
        ])?;
        remote_ref(&directory)?
    };
    let fetched = if cloned {
        cached.clone()
    } else {
        let spec = format!("{remote_ref}:index.yaml");
        let output = run_git(&["-C", &directory.to_string_lossy(), "show", &spec])?;
        parse_index(&String::from_utf8_lossy(&output.stdout))?
    };

    Ok(PreparedRepository {
        directory,
        cached,
        fetched,
        remote_ref,
    })
}

fn remote_ref(directory: &Path) -> Result<String> {
    let directory = directory.to_string_lossy();
    let output = git_raw(&[
        "-C",
        &directory,
        "symbolic-ref",
        "--quiet",
        "--short",
        "refs/remotes/origin/HEAD",
    ])?;
    if output.status.success() {
        let reference = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !reference.is_empty() {
            return Ok(reference);
        }
    }
    let output = run_git(&["-C", &directory, "rev-parse", "--abbrev-ref", "HEAD"])?;
    let branch = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if branch.is_empty() || branch == "HEAD" {
        bail!("could not determine scaffold repository default branch");
    }
    Ok(format!("origin/{branch}"))
}

fn choose_flavor(
    requested: Option<&str>,
    index: &Index,
    interactive: bool,
    input: &mut dyn BufRead,
    output: &mut dyn Write,
) -> Result<String> {
    if let Some(name) = requested {
        return Ok(name.to_string());
    }
    if !interactive {
        bail!("interactive scaffold selection required; pass --flavor NAME or run in a terminal");
    }
    if index.folders.is_empty() {
        bail!("scaffold index.yaml contains no flavors");
    }

    writeln!(output, "Available scaffold flavors:")?;
    for (position, name) in index.folders.keys().enumerate() {
        writeln!(output, "  {}. {}", position + 1, name)?;
    }
    loop {
        write!(output, "Select a flavor [1-{}]: ", index.folders.len())?;
        output.flush()?;
        let mut answer = String::new();
        if input.read_line(&mut answer)? == 0 {
            bail!("input closed while selecting a scaffold flavor");
        }
        if let Ok(position) = answer.trim().parse::<usize>() {
            if let Some(name) = index.folders.keys().nth(position.saturating_sub(1)) {
                if position > 0 {
                    return Ok(name.clone());
                }
            }
        }
        writeln!(output, "Enter a number from 1 to {}.", index.folders.len())?;
    }
}

fn confirm_update(
    flavor: &str,
    cached: Option<&Folder>,
    fetched: Option<&Folder>,
    input: &mut dyn BufRead,
    output: &mut dyn Write,
) -> Result<bool> {
    let cached_sha = cached
        .map(|entry| short_sha(&entry.sha))
        .unwrap_or_else(|| "missing".to_string());
    let fetched_sha = fetched
        .map(|entry| short_sha(&entry.sha))
        .unwrap_or_else(|| "missing".to_string());
    write!(
        output,
        "Scaffold flavor '{flavor}' has an update available (cached {cached_sha}, fetched {fetched_sha}). Update repository? [y/N] "
    )?;
    output.flush()?;
    let mut answer = String::new();
    if input.read_line(&mut answer)? == 0 {
        bail!("input closed while confirming scaffold update");
    }
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn make_scaffold(repository_dir: PathBuf, flavor: String, sha: String) -> Result<Scaffold> {
    validate_flavor(&flavor)?;
    let flavor_dir = repository_dir.join(&flavor);
    if !flavor_dir.is_dir() {
        bail!(
            "scaffold flavor directory {} does not exist",
            flavor_dir.display()
        );
    }
    if !flavor_dir.join("Dockerfile").is_file() {
        bail!("scaffold flavor '{}' has no Dockerfile", flavor);
    }
    if sha.trim().is_empty() {
        bail!("scaffold flavor '{flavor}' has an empty SHA in index.yaml");
    }
    Ok(Scaffold {
        repository_dir,
        flavor_dir,
        flavor,
        sha,
    })
}

fn validate_flavor(name: &str) -> Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        bail!("invalid scaffold flavor '{name}'; expected a plain directory name");
    }
    Ok(())
}

fn available_flavors(index: &Index) -> String {
    if index.folders.is_empty() {
        "none".to_string()
    } else {
        index.folders.keys().cloned().collect::<Vec<_>>().join(", ")
    }
}

fn short_sha(sha: &str) -> String {
    sha.chars().take(12).collect()
}

fn read_index(path: &Path) -> Result<Index> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("failed to read scaffold index {}", path.display()))?;
    parse_index(&text).with_context(|| format!("invalid scaffold index {}", path.display()))
}

fn parse_index(text: &str) -> Result<Index> {
    let index: Index = serde_yaml::from_str(text).context("could not parse index.yaml")?;
    if index.schema != 1 {
        bail!(
            "unsupported scaffold index schema {} (expected 1)",
            index.schema
        );
    }
    if index.folders.is_empty() {
        bail!("scaffold index.yaml contains no flavors");
    }
    for (name, folder) in &index.folders {
        validate_flavor(name)?;
        if folder.sha.trim().is_empty() {
            bail!("scaffold flavor '{name}' has an empty SHA");
        }
    }
    Ok(index)
}

fn git_raw(args: &[&str]) -> Result<Output> {
    Command::new("git")
        .args(args)
        .output()
        .with_context(|| format!("failed to run git {}", args.join(" ")))
}

fn run_git(args: &[&str]) -> Result<Output> {
    let output = git_raw(args)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("git {} failed: {}", args.join(" "), stderr.trim());
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn git(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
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

    fn make_repository(sha: &str) -> tempfile::TempDir {
        let repo = tempfile::TempDir::new().expect("tempdir");
        fs::create_dir_all(repo.path().join("generic")).expect("mkdir");
        fs::write(
            repo.path().join("index.yaml"),
            format!("schema: 1\nfolders:\n  generic:\n    sha: \"{sha}\"\n    files: 1\n"),
        )
        .expect("write index");
        fs::write(repo.path().join("generic/Dockerfile"), "FROM scratch\n").expect("write");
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

    fn commit_update(repo: &Path, sha: &str) {
        fs::write(
            repo.join("index.yaml"),
            format!("schema: 1\nfolders:\n  generic:\n    sha: \"{sha}\"\n    files: 1\n"),
        )
        .expect("write index");
        fs::write(repo.join("generic/Dockerfile"), "FROM scratch\n# updated\n").expect("write");
        git(repo, &["add", "."]);
        git(
            repo,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "update",
            ],
        );
    }

    #[test]
    fn parses_repository_index() {
        let index = parse_index(
            "schema: 1\ngenerated_at: \"2026-01-01T00:00:00Z\"\nfolders:\n  generic:\n    sha: \"abc123\"\n    files: 1\n",
        )
        .expect("parse");
        assert_eq!(index.schema, 1);
        assert_eq!(index.folders["generic"].sha, "abc123");
    }

    #[test]
    fn rejects_unsafe_flavor_names_and_empty_shas() {
        let error = parse_index("schema: 1\nfolders:\n  ../escape:\n    sha: abc\n")
            .expect_err("unsafe name should fail");
        assert!(error.to_string().contains("invalid scaffold flavor"));
        let error = parse_index("schema: 1\nfolders:\n  generic:\n    sha: \"\"\n")
            .expect_err("empty SHA should fail");
        assert!(error.to_string().contains("empty SHA"));
    }

    #[test]
    fn cache_directory_is_stable_and_repository_specific() {
        let root = Path::new("/tmp/cache");
        let first = cache_directory("https://example.test/one", root);
        assert_eq!(first, cache_directory("https://example.test/one", root));
        assert_ne!(first, cache_directory("https://example.test/two", root));
    }

    #[test]
    fn image_reference_includes_flavor_and_sha() {
        let selected = Scaffold {
            repository_dir: PathBuf::from("/tmp/repo"),
            flavor_dir: PathBuf::from("/tmp/repo/generic"),
            flavor: "generic".to_string(),
            sha: "ABCDEF1234567890".to_string(),
        };
        assert_eq!(
            image_reference("My Project", &selected),
            "localhost/ai-sandbox:my-project-generic-abcdef123456"
        );
    }

    #[test]
    fn menu_selects_requested_flavor_and_requires_input_when_noninteractive() {
        let index =
            parse_index("schema: 1\nfolders:\n  alpha:\n    sha: aaa\n  beta:\n    sha: bbb\n")
                .expect("parse");
        let mut input = Cursor::new("2\n");
        let mut output = Vec::new();
        let selected = choose_flavor(None, &index, true, &mut input, &mut output).expect("select");
        assert_eq!(selected, "beta");
        assert!(String::from_utf8(output).expect("utf8").contains("alpha"));

        let error = choose_flavor(None, &index, false, &mut Cursor::new(""), &mut Vec::new())
            .expect_err("noninteractive selection should fail");
        assert!(error.to_string().contains("--flavor"));
    }

    #[test]
    fn resolve_prompts_for_flavor_when_omitted() {
        let repo = make_repository("old-sha");
        fs::create_dir_all(repo.path().join("zeta")).expect("mkdir zeta");
        fs::write(repo.path().join("zeta/Dockerfile"), "FROM scratch\n").expect("write zeta");
        fs::write(
            repo.path().join("index.yaml"),
            "schema: 1\nfolders:\n  generic:\n    sha: \"old-sha\"\n    files: 1\n  zeta:\n    sha: \"zeta-sha\"\n    files: 1\n",
        )
        .expect("write index");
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
                "add zeta",
            ],
        );

        let cache = tempfile::TempDir::new().expect("tempdir");
        let repository = repo.path().to_string_lossy().into_owned();
        let mut output = Vec::new();
        let selected = resolve_with_io(
            &repository,
            None,
            cache.path(),
            true,
            &mut Cursor::new("2\n"),
            &mut output,
        )
        .expect("interactive selection");
        assert_eq!(selected.flavor, "zeta");
        let output = String::from_utf8(output).expect("utf8");
        assert!(output.contains("Available scaffold flavors:"));
        assert!(output.contains("1. generic"));
        assert!(output.contains("2. zeta"));
        assert!(output.contains("Select a flavor [1-2]"));
    }

    #[test]
    fn update_decline_keeps_cached_sha_and_accept_fast_forwards() {
        let repo = make_repository("old-sha");
        let cache = tempfile::TempDir::new().expect("tempdir");
        let repository = repo.path().to_string_lossy().into_owned();
        let initial = resolve_with_io(
            &repository,
            Some("generic"),
            cache.path(),
            false,
            &mut Cursor::new(""),
            &mut Vec::new(),
        )
        .expect("initial clone");
        assert_eq!(initial.sha, "old-sha");

        commit_update(repo.path(), "new-sha");
        let noninteractive = resolve_with_io(
            &repository,
            Some("generic"),
            cache.path(),
            false,
            &mut Cursor::new(""),
            &mut Vec::new(),
        )
        .expect("use cached flavor without updating");
        assert_eq!(noninteractive.sha, "old-sha");

        let mut decline_output = Vec::new();
        let declined = resolve_with_io(
            &repository,
            Some("generic"),
            cache.path(),
            true,
            &mut Cursor::new("n\n"),
            &mut decline_output,
        )
        .expect("decline update");
        assert_eq!(declined.sha, "old-sha");
        assert!(
            String::from_utf8(decline_output)
                .expect("utf8")
                .contains("Update repository")
        );

        let accepted = resolve_with_io(
            &repository,
            Some("generic"),
            cache.path(),
            true,
            &mut Cursor::new("y\n"),
            &mut Vec::new(),
        )
        .expect("accept update");
        assert_eq!(accepted.sha, "new-sha");
    }

    #[test]
    fn normalizes_relative_repository_paths() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let repository = dir.path().join("scaffolds");
        fs::create_dir(&repository).expect("mkdir");
        assert_eq!(
            normalize_repository("scaffolds", dir.path()).expect("normalize"),
            repository
                .canonicalize()
                .expect("canonical")
                .to_string_lossy()
        );
        assert_eq!(
            normalize_repository("https://example.test/scaffolds", dir.path()).expect("normalize"),
            "https://example.test/scaffolds"
        );
    }
}
