//! Git index checks run by `cargo xtask rules`.
//!
//! `git ls-files` lists the index, so a path added with `git add -f` fails
//! here before it can be committed.

use std::path::Path;
use std::process::Command;

/// Local agent directories that stay out of Git (AGENTS.md "Engineering Harness";
/// all three are gitignored).
const LOCAL_ONLY_DIRECTORIES: &[&str] = &[".agents", ".claude", ".codex"];

/// Environment-file names that may be tracked (the `.dockerignore` allow-list).
const TRACKABLE_ENV_FILES: &[&str] = &[".env.example"];

/// Fails when the Git index holds a local-only or environment file, or lacks
/// the application lockfile. Skipped with a notice when `root` has no Git
/// metadata (for example the CI container, whose build context excludes `.git`).
pub(crate) fn verify_tracked_paths(root: &Path) -> Result<(), String> {
    verify_index(root, Command::new("git"))
}

/// `git` is the command used to read the index; production inherits the Git
/// environment so a hook checks the index actually being committed.
fn verify_index(root: &Path, mut git: Command) -> Result<(), String> {
    if !root.join(".git").exists() {
        println!(
            "xtask rules: no Git metadata at {}; tracked-path checks skipped",
            root.display()
        );
        return Ok(());
    }
    let output = git
        .args(["ls-files", "-z"])
        .current_dir(root)
        .output()
        .map_err(|error| format!("failed to run git ls-files: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git ls-files failed with status {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let listing = String::from_utf8_lossy(&output.stdout);
    let violations = tracked_path_violations(listing.split('\0').filter(|path| !path.is_empty()));
    if violations.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "Git index violations:\n  {}",
            violations.join("\n  ")
        ))
    }
}

fn tracked_path_violations<'a>(paths: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut violations = Vec::new();
    let mut lockfile_tracked = false;
    for path in paths {
        lockfile_tracked |= path == "Cargo.lock";
        let mut components = path.split('/');
        let file_name = path.rsplit('/').next().unwrap_or(path);
        if let Some(directory) = components.find(|part| LOCAL_ONLY_DIRECTORIES.contains(part)) {
            violations.push(format!(
                "{path}: {directory}/ is local-only and must not be tracked or staged \
                 (AGENTS.md Engineering Harness); unstage it with `git rm --cached`"
            ));
        } else if (file_name == ".env" || file_name.starts_with(".env."))
            && !TRACKABLE_ENV_FILES.contains(&file_name)
        {
            violations.push(format!(
                "{path}: environment files may hold credentials and must not be tracked \
                 or staged; only {TRACKABLE_ENV_FILES:?} may be"
            ));
        }
    }
    if !lockfile_tracked {
        violations
            .push("Cargo.lock: the application lockfile must be tracked (normal 02)".to_owned());
    }
    violations
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::temporary_test_root;
    use std::fs;

    /// A `git` command that ignores an inherited repository (for example when
    /// the tests run inside a Git hook), so it only touches the temporary root.
    fn isolated_git() -> Command {
        let mut command = Command::new("git");
        for variable in [
            "GIT_DIR",
            "GIT_INDEX_FILE",
            "GIT_WORK_TREE",
            "GIT_COMMON_DIR",
        ] {
            command.env_remove(variable);
        }
        command
    }

    fn git(root: &Path, arguments: &[&str]) {
        let status = isolated_git()
            .args(arguments)
            .current_dir(root)
            .status()
            .expect("git should run");
        assert!(status.success(), "git {arguments:?} failed");
    }

    #[test]
    fn accepts_an_ordinary_index() {
        let paths = [
            "Cargo.lock",
            "Cargo.toml",
            ".gitignore",
            ".dockerignore",
            ".env.example",
            ".envrc",
            ".environment.json",
            ".env-foo",
            "desktop/ui/src/environment.ts",
            "docs-public/agents.md",
        ];
        assert_eq!(tracked_path_violations(paths), Vec::<String>::new());
    }

    #[test]
    fn rejects_local_only_directories_env_files_and_a_missing_lockfile() {
        let violations = tracked_path_violations([
            ".agents/rust_dev_harness/HARNESS.toml",
            "skill_backcraft/.claude/settings.json",
            ".codex/provenance.json",
            ".env",
            "desktop/ui/.env.local",
            "config/.env.production",
        ]);
        assert_eq!(violations.len(), 7, "{violations:#?}");
        for expected in [
            ".agents/rust_dev_harness/HARNESS.toml: .agents/ is local-only",
            "skill_backcraft/.claude/settings.json: .claude/ is local-only",
            ".codex/provenance.json: .codex/ is local-only",
            ".env: environment files",
            "desktop/ui/.env.local: environment files",
            "config/.env.production: environment files",
            "Cargo.lock: the application lockfile must be tracked",
        ] {
            assert!(
                violations
                    .iter()
                    .any(|violation| violation.starts_with(expected)),
                "missing {expected:?} in {violations:#?}"
            );
        }
    }

    #[test]
    fn skips_without_git_metadata() {
        let root = temporary_test_root("tracked-paths-no-git");
        fs::create_dir(&root).expect("test root should be created");
        assert_eq!(verify_tracked_paths(&root), Ok(()));
        fs::remove_dir_all(root).expect("test root should be removed");
    }

    #[test]
    fn rejects_a_force_added_private_path_in_the_index() {
        let root = temporary_test_root("tracked-paths-forced");
        fs::create_dir_all(root.join(".agents")).expect("test root should be created");
        fs::write(root.join(".gitignore"), ".agents/\n").expect("gitignore should be written");
        fs::write(root.join("Cargo.lock"), "").expect("lockfile should be written");
        fs::write(root.join(".agents/profile.md"), "").expect("private file should be written");
        git(&root, &["init", "--quiet"]);
        git(&root, &["add", ".gitignore", "Cargo.lock"]);
        assert_eq!(verify_index(&root, isolated_git()), Ok(()));

        git(&root, &["add", "--force", ".agents/profile.md"]);
        let error = verify_index(&root, isolated_git()).expect_err("staged private path must fail");
        assert!(
            error.contains(".agents/profile.md: .agents/ is local-only"),
            "{error}"
        );

        fs::remove_dir_all(root).expect("test root should be removed");
    }
}
