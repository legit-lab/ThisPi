//! Isolated workspace management (`inherit`, `share`, `branch`) via git worktrees.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use super::channels::validate_worker_name;
use crate::resources::paths::canonicalize;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkspaceMode {
    #[default]
    Inherit,
    Share,
    Branch,
}

impl WorkspaceMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::Share => "share",
            Self::Branch => "branch",
        }
    }

    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            None | Some("inherit") => Ok(Self::Inherit),
            Some("share") => Ok(Self::Share),
            Some("branch") => Ok(Self::Branch),
            Some(other) => Err(format!("Unknown workspace mode `{other}`. Use inherit, share, or branch.")),
        }
    }
}

/// Prepared worker directory and optional git worktree cleanup metadata.
#[derive(Clone, Debug)]
pub struct PreparedWorkspace {
    pub mode: WorkspaceMode,
    pub path: PathBuf,
    worktree: Option<OwnedWorktree>,
}

#[derive(Clone, Debug)]
struct OwnedWorktree {
    repo_root: PathBuf,
    root: PathBuf,
}

impl PreparedWorkspace {
    pub fn inherited(cwd: &Path) -> Self {
        Self { mode: WorkspaceMode::Inherit, path: cwd.to_path_buf(), worktree: None }
    }

    /// Create an isolated git worktree under `worktree_root` for `share` or `branch`.
    pub fn prepare(
        mode: WorkspaceMode,
        parent_cwd: &Path,
        worktree_root: &Path,
        worker_name: &str,
        tag: &str,
    ) -> Result<Self, String> {
        if mode == WorkspaceMode::Inherit {
            return Ok(Self::inherited(parent_cwd));
        }
        validate_worker_name(worker_name)?;
        if tag.is_empty() || !tag.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')) {
            return Err("Invalid swarm worktree tag.".into());
        }

        let parent_cwd = canonicalize(parent_cwd);
        let repo_root = git_top_level(&parent_cwd).ok_or_else(|| {
            format!(
                "Workspace `{}` requires a Git repository. Use workspace:\"inherit\" to share the current directory.",
                mode.as_str()
            )
        })?;
        let subdir = parent_cwd.strip_prefix(&repo_root).ok();
        let worktree_root = std::path::absolute(worktree_root)
            .map_err(|err| format!("Failed to resolve the swarm worktree parent directory ({err})."))?;
        fs::create_dir_all(&worktree_root)
            .map_err(|err| format!("Failed to create the swarm worktree parent directory ({err})."))?;
        let root = canonicalize(&worktree_root).join(format!("swarm-{worker_name}-{tag}"));
        match root.symlink_metadata() {
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(format!("Could not check worktree path `{}` ({err}).", root.display())),
            Ok(_) => return Err(format!("Worktree path `{}` already exists.", root.display())),
        }

        let mut cmd = git(&repo_root);
        cmd.args(["worktree", "add", "--quiet"]);
        if mode == WorkspaceMode::Branch {
            cmd.arg("-b").arg(format!("swarm/{worker_name}-{tag}"));
        } else {
            cmd.arg("--detach");
        }
        let status = cmd
            .arg("--")
            .arg(&root)
            .arg("HEAD")
            .status()
            .map_err(|err| format!("Failed to run git worktree add ({err})."))?;
        if !status.success() {
            return Err(format!("Git could not create worktree `{}` ({status}).", root.display()));
        }
        let path =
            subdir.filter(|path| !path.as_os_str().is_empty()).map_or_else(|| root.clone(), |sub| root.join(sub));
        Ok(Self { mode, path, worktree: Some(OwnedWorktree { repo_root, root }) })
    }

    /// Remove the worktree created by `prepare`. An error includes the path kept for recovery.
    pub fn cleanup(&self) -> Result<(), String> {
        let Some(OwnedWorktree { repo_root, root }) = &self.worktree else { return Ok(()) };
        let retained = || format!("Worktree retained at `{}`", root.display());
        match root.symlink_metadata() {
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(format!("{}. Could not check its directory ({err}).", retained())),
            Ok(meta) if meta.is_dir() && canonicalize(root) == *root => {}
            Ok(_) => return Err(format!("{}. Its directory has been replaced or redirected.", retained())),
        }
        let status = git(repo_root)
            .args(["worktree", "remove", "--"])
            .arg(root)
            .status()
            .map_err(|err| format!("{}. Could not run git worktree remove ({err}).", retained()))?;
        if !status.success() {
            return Err(format!("{}. Git declined removal ({status}).", retained()));
        }
        Ok(())
    }
}

fn git(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

fn git_top_level(dir: &Path) -> Option<PathBuf> {
    let output = git(dir).args(["rev-parse", "--show-toplevel"]).stdout(Stdio::piped()).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let path = Path::new(text.strip_suffix('\n')?);
    path.is_absolute().then(|| canonicalize(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let output = git(dir)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.test", "-c", "commit.gpgsign=false"])
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn init_repo(dir: &Path) -> PathBuf {
        let repo = dir.join("main checkout");
        fs::create_dir_all(repo.join("subdir")).unwrap();
        fs::write(repo.join("subdir/tracked.txt"), "original").unwrap();
        run_git(&repo, &["init", "-q"]);
        run_git(&repo, &["add", "--", "subdir/tracked.txt"]);
        run_git(&repo, &["commit", "-qm", "Initial commit"]);
        repo
    }

    #[test]
    fn cleanup_uses_owned_root_and_preserves_worker_branch() {
        let temp = tempfile::tempdir().unwrap();
        let repo = init_repo(temp.path());
        let roots = temp.path().join("worker trees");
        let mut workspace =
            PreparedWorkspace::prepare(WorkspaceMode::Branch, &repo.join("subdir"), &roots, "worker", "1").unwrap();
        let root = roots.join("swarm-worker-1");
        assert_eq!(workspace.path, canonicalize(&root).join("subdir"));
        run_git(&workspace.path, &["commit", "--allow-empty", "-qm", "Worker commit"]);
        let worker_head = run_git(&workspace.path, &["rev-parse", "HEAD"]);

        workspace.path = repo.clone();
        workspace.cleanup().unwrap();
        workspace.cleanup().unwrap();
        assert!(!root.exists());
        assert_eq!(run_git(&repo, &["rev-parse", "refs/heads/swarm/worker-1"]), worker_head);
        assert_eq!(fs::read_to_string(repo.join("subdir/tracked.txt")).unwrap(), "original");
    }

    #[test]
    fn cleanup_reports_path_and_preserves_dirty_files() {
        let temp = tempfile::tempdir().unwrap();
        let repo = init_repo(temp.path());
        let roots = temp.path().join("worker trees");
        let workspace = PreparedWorkspace::prepare(WorkspaceMode::Share, &repo, &roots, "worker", "2").unwrap();
        let tracked = workspace.path.join("subdir/tracked.txt");
        fs::write(&tracked, "modified").unwrap();
        let err = workspace.cleanup().unwrap_err();
        assert!(err.contains(&workspace.path.display().to_string()));
        assert_eq!(fs::read_to_string(&tracked).unwrap(), "modified");

        fs::write(tracked, "original").unwrap();
        let untracked = workspace.path.join("untracked.txt");
        fs::write(&untracked, "worker data").unwrap();
        assert!(workspace.cleanup().is_err());
        assert_eq!(fs::read_to_string(untracked).unwrap(), "worker data");
    }

    #[test]
    fn prepare_rejects_invalid_names_and_existing_paths() {
        let temp = tempfile::tempdir().unwrap();
        let repo = init_repo(temp.path());
        let roots = temp.path().join("worker trees");
        for (worker, tag) in [("../worker", "1"), ("worker", "../1"), ("worker", "..\\1"), ("worker", "")] {
            assert!(PreparedWorkspace::prepare(WorkspaceMode::Share, &repo, &roots, worker, tag).is_err());
        }
        assert!(!roots.exists());

        let occupied = roots.join("swarm-worker-1");
        fs::create_dir_all(&occupied).unwrap();
        assert!(PreparedWorkspace::prepare(WorkspaceMode::Share, &repo, &roots, "worker", "1").is_err());
        assert!(occupied.is_dir());
        assert!(!occupied.join(".git").exists());
    }
}
