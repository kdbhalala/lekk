//! Git worktrees via the `git` CLI.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::{Error, Result};
use crate::model::Workspace;

fn git(repo: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()?;
    if !out.status.success() {
        return Err(Error::Git(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Create worktree `path` on a new branch `branch`.
pub fn create_worktree(repo: &Path, path: &Path, branch: &str) -> Result<()> {
    let path_str = path.to_string_lossy();
    git(repo, &["worktree", "add", "-b", branch, &path_str])?;
    Ok(())
}

/// List worktrees of `repo`. Detached worktrees get an empty branch.
pub fn list_worktrees(repo: &Path) -> Result<Vec<Workspace>> {
    let out = git(repo, &["worktree", "list", "--porcelain"])?;
    let mut result = Vec::new();
    let mut current: Option<PathBuf> = None;
    let mut branch = String::new();
    for line in out.lines().chain(std::iter::once("")) {
        if line.is_empty() {
            if let Some(path) = current.take() {
                result.push(Workspace {
                    repo_path: repo.to_path_buf(),
                    worktree_path: path,
                    branch: std::mem::take(&mut branch),
                });
            }
        } else if let Some(p) = line.strip_prefix("worktree ") {
            current = Some(PathBuf::from(p));
        } else if let Some(b) = line.strip_prefix("branch refs/heads/") {
            branch = b.to_string();
        }
    }
    Ok(result)
}

/// Remove worktree `path`. Fails when it has uncommitted changes.
pub fn remove_worktree(repo: &Path, path: &Path) -> Result<()> {
    let path_str = path.to_string_lossy();
    git(repo, &["worktree", "remove", &path_str])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Temp repo with one commit. Dir name is unique per test name and process.
    fn temp_repo(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lekk-git-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]).unwrap();
        git(
            &dir,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ],
        )
        .unwrap();
        dir
    }

    #[test]
    fn worktree_create_list_remove() {
        let repo = temp_repo("wt");
        let wt = std::env::temp_dir().join(format!("lekk-git-linked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&wt);

        create_worktree(&repo, &wt, "feat-x").unwrap();
        let listed = list_worktrees(&repo).unwrap();
        assert!(listed.iter().any(|w| w.branch == "feat-x"
            && w.worktree_path.canonicalize().unwrap() == wt.canonicalize().unwrap()));

        remove_worktree(&repo, &wt).unwrap();
        let listed = list_worktrees(&repo).unwrap();
        assert!(!listed.iter().any(|w| w.branch == "feat-x"));

        let _ = std::fs::remove_dir_all(&repo);
    }
}
