//! Git worktrees via the `git` CLI.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Component;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::error::{Error, Result};
use crate::model::Workspace;

fn command(repo: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.args([
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "diff.external=",
        "-c",
        "core.pager=cat",
        "--literal-pathspecs",
        "-C",
    ])
    .arg(repo)
    .env("GIT_CONFIG_NOSYSTEM", "1")
    .env("GIT_CONFIG_GLOBAL", "/dev/null")
    .env("GIT_ATTR_NOSYSTEM", "1");
    cmd
}

fn git(repo: &Path, args: &[&str]) -> Result<String> {
    run(command(repo).args(args))
}

/// The user's environment lookup, such as `std::env::var_os`.
type Env<'a> = &'a dyn Fn(&str) -> Option<std::ffi::OsString>;

/// Git with the user's own global and system config, for commands that act as them: commit
/// needs their identity, push their credential helper. Hooks, fsmonitor, external diff and pager
/// stay off.
fn as_user(repo: &Path, args: &[&str], env: Env) -> Result<String> {
    let mut cmd = command(repo);
    for var in ["GIT_CONFIG_GLOBAL", "GIT_CONFIG_NOSYSTEM"] {
        match env(var) {
            Some(value) => cmd.env(var, value),
            None => cmd.env_remove(var),
        };
    }
    run(cmd.args(args))
}

fn run(cmd: &mut Command) -> Result<String> {
    let out = cmd.output()?;
    if !out.status.success() {
        return Err(Error::Git(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn repository_root(path: &Path) -> Result<PathBuf> {
    let root = git(path, &["rev-parse", "--show-toplevel"])?;
    Ok(PathBuf::from(root.trim_end_matches('\n')))
}

pub fn is_repository(path: &Path) -> bool {
    git(path, &["rev-parse", "--is-inside-work-tree"]).is_ok_and(|text| text.trim() == "true")
}

/// Commit the index, or stage all changes when the index is empty.
pub fn commit(repo: &Path, message: &str) -> Result<String> {
    commit_as(repo, message, &|var| std::env::var_os(var))
}

fn commit_as(repo: &Path, message: &str, env: Env) -> Result<String> {
    if message.trim().is_empty() {
        return Err(Error::Git("enter a commit message".into()));
    }
    let status = changed_paths(repo)?;
    let changes = changes(&status)?;
    if git(repo, &["diff", "--cached", "--name-only", "--no-ext-diff", "-z"])?.is_empty() {
        for change in changes {
            validate_file(repo, change.path)?;
            if let Some(old) = change.old {
                validate_file(repo, old)?;
            }
        }
        git(repo, &["add", "-A", "--"])?;
    }
    as_user(repo, &["commit", "-m", message], env)
}

/// True when the repository has at least one remote to push to.
pub fn has_remote(repo: &Path) -> bool {
    git(repo, &["remote"]).is_ok_and(|out| !out.trim().is_empty())
}

pub fn push(repo: &Path) -> Result<String> {
    let env: Env = &|var| std::env::var_os(var);
    if git(repo, &["rev-parse", "--abbrev-ref", "@{upstream}"]).is_ok() {
        as_user(repo, &["push"], env)
    } else {
        as_user(repo, &["push", "--set-upstream", "origin", "HEAD"], env)
    }
}

/// Create worktree `path` on a new branch `branch`.
pub fn create_worktree(repo: &Path, path: &Path, branch: &str) -> Result<()> {
    validate_branch(repo, branch)?;
    let path_str = path.to_string_lossy();
    git(repo, &["worktree", "add", "-b", branch, &path_str])?;
    Ok(())
}

/// List worktrees of `repo`. Detached worktrees get an empty branch.
pub fn list_worktrees(repo: &Path) -> Result<Vec<Workspace>> {
    let out = git(repo, &["worktree", "list", "--porcelain", "-z"])?;
    let mut result = Vec::new();
    let mut current: Option<PathBuf> = None;
    let mut branch = String::new();
    for line in out.split_terminator('\0').chain(std::iter::once("")) {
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

/// Resolve a registered linked worktree strictly below the repository's managed sibling directory.
pub fn managed_worktree(repo: &Path, path: &Path) -> Result<Workspace> {
    let repo = repo.canonicalize()?;
    let canonical = path.canonicalize()?;
    let base = managed_root(&repo)?;
    let outside = || Error::Git("worktree is outside the managed directory".into());
    let relative = canonical.strip_prefix(&base).map_err(|_| outside())?;
    if relative.as_os_str().is_empty() || canonical == repo || canonical != path || base.canonicalize()? != base {
        return Err(outside());
    }
    let mut worktrees = list_worktrees(&repo)?.into_iter();
    if worktrees.next().is_none_or(|w| w.worktree_path != repo) {
        return Err(Error::Git("expected primary repository root".into()));
    }
    worktrees.find(|w| w.worktree_path == path)
        .ok_or_else(|| Error::Git("expected a registered linked worktree".into()))
}

pub fn worktree_clean(path: &Path) -> Result<bool> {
    Ok(changed_paths(path)?.is_empty())
}

pub fn branch_merged(repo: &Path, branch: &str) -> Result<bool> {
    if branch.is_empty() {
        return Ok(false);
    }
    validate_branch(repo, branch)?;
    let reference = format!("refs/heads/{branch}");
    let output = command(repo).args(["merge-base", "--is-ancestor", &reference, "HEAD"]).output()?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(Error::Git(String::from_utf8_lossy(&output.stderr).trim().into())),
    }
}

pub fn remove_managed_worktree(ws: &Workspace, force: bool) -> Result<()> {
    let current = managed_worktree(&ws.repo_path, &ws.worktree_path)?;
    if current.branch != ws.branch {
        return Err(Error::Git("worktree branch changed".into()));
    }
    let mut cmd = command(&current.repo_path);
    cmd.args(["worktree", "remove"]);
    if force {
        cmd.arg("--force");
    }
    let out = cmd.arg("--").arg(&current.worktree_path).output()?;
    if !out.status.success() {
        return Err(Error::Git(String::from_utf8_lossy(&out.stderr).trim().into()));
    }
    Ok(())
}

pub fn delete_branch(repo: &Path, branch: &str) -> Result<()> {
    validate_branch(repo, branch)?;
    git(repo, &["branch", "-D", "--", branch])?;
    Ok(())
}

fn managed_root(repo: &Path) -> Result<PathBuf> {
    let mut name = repo.file_name()
        .ok_or_else(|| Error::Git("missing repo name".into()))?
        .to_owned();
    name.push("-worktrees");
    Ok(repo.with_file_name(name))
}

fn validate_branch(repo: &Path, branch: &str) -> Result<()> {
    let checked = git(repo, &["check-ref-format", "--branch", branch])?;
    if checked.strip_suffix('\n') != Some(branch) {
        return Err(Error::Git("expected a literal branch name".into()));
    }
    Ok(())
}

pub fn review_worktree(repo: &Path, branch: &str) -> Result<Workspace> {
    let repo = repo.canonicalize()?;
    let root = git(&repo, &["rev-parse", "--show-toplevel"])?;
    if Path::new(root.trim_end_matches('\n')) != repo {
        return Err(Error::Git("expected repository root".into()));
    }
    validate_branch(&repo, branch)?;
    let path = managed_root(&repo)?.join(branch);
    // Create each parent without following links out of the sibling worktree directory.
    let base = repo.parent().unwrap();
    let mut parent = base.to_owned();
    for part in path
        .parent()
        .unwrap()
        .strip_prefix(base)
        .unwrap()
        .components()
    {
        parent.push(part);
        match fs::create_dir(&parent) {
            Ok(()) => (),
            Err(e)
                if e.kind() == io::ErrorKind::AlreadyExists
                    && fs::symlink_metadata(&parent)?.is_dir() => {}
            Err(e) => return Err(e.into()),
        }
    }
    if fs::symlink_metadata(&path).is_ok() {
        return Err(Error::Git("worktree path already exists".into()));
    }
    create_worktree(&repo, &path, branch)?;
    Ok(Workspace {
        repo_path: repo,
        worktree_path: path,
        branch: branch.into(),
    })
}

struct Change<'a> {
    path: &'a str,
    old: Option<&'a str>,
    status: &'static str,
    staged: bool,
    recreated: bool,
}

fn changed_paths(repo: &Path) -> Result<String> {
    if !git(repo, &["rev-parse", "--show-prefix"])?
        .trim_end_matches('\n')
        .is_empty()
    {
        return Err(Error::Git("expected worktree root".into()));
    }
    let output = command(repo)
        .args([
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--find-renames",
        ])
        .output()?;
    if !output.status.success() {
        return Err(Error::Git(String::from_utf8_lossy(&output.stderr).into()));
    }
    String::from_utf8(output.stdout).map_err(|_| Error::Git("non-UTF-8 filename".into()))
}

fn changes(status: &str) -> Result<Vec<Change<'_>>> {
    let mut fields = status.split_terminator('\0');
    let mut untracked = HashSet::new();
    let mut changes = Vec::new();
    while let Some(entry) = fields.next() {
        let path = entry
            .get(3..)
            .ok_or_else(|| Error::Git("invalid git status".into()))?;
        let xy = &entry[..2];
        let old = if xy.contains('R') {
            Some(
                fields
                    .next()
                    .ok_or_else(|| Error::Git("invalid rename".into()))?,
            )
        } else {
            None
        };
        let status = if xy == "??" {
            "untracked"
        } else if old.is_some() {
            "renamed"
        } else if xy.contains('D') {
            "deleted"
        } else if xy.contains('A') {
            "added"
        } else {
            "modified"
        };
        if status == "untracked" {
            untracked.insert(path);
        }
        changes.push(Change {
            path,
            old,
            status,
            staged: xy.ends_with(' '),
            recreated: false,
        });
    }
    // A staged deletion followed by recreation produces two porcelain entries.
    let mut recreated = HashSet::new();
    for c in &mut changes {
        if c.status == "deleted" && untracked.contains(c.path) {
            c.status = "modified";
            c.staged = false;
            c.recreated = true;
            recreated.insert(c.path);
        }
    }
    changes.retain(|c| c.status != "untracked" || !recreated.contains(c.path));
    Ok(changes)
}

pub struct FileDiff {
    pub path: String,
    pub status: &'static str,
    pub staged: bool,
    pub additions: u32,
    pub deletions: u32,
    pub patch: String,
}

const PATCH_LIMIT: usize = 200 * 1024;
fn file_diff(repo: &Path, change: &Change<'_>) -> Result<Option<FileDiff>> {
    let new_file = matches!(change.status, "added" | "untracked");
    let mut cmd = command(repo);
    cmd.args([
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--find-renames",
        "--numstat",
        "--patch",
    ]);
    if new_file {
        cmd.args(["--no-index", "--", "/dev/null"]);
    } else if change.recreated {
        cmd.arg(format!("HEAD:{}", change.path)).arg("--");
    } else {
        cmd.args(["HEAD", "--"]);
        if let Some(old) = change.old {
            cmd.arg(old);
        }
    }
    let mut child = cmd.arg(change.path).stdout(Stdio::piped()).spawn()?;
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut stats = String::new();
    let mut additions = 0u32;
    let mut deletions = 0u32;
    while stdout.read_line(&mut stats)? > 0 && stats != "\n" {
        let mut fields = stats.split('\t');
        let mut count = || fields.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        additions = additions.saturating_add(count());
        deletions = deletions.saturating_add(count());
        stats.clear();
    }

    let mut bytes = Vec::new();
    stdout
        .by_ref()
        .take((PATCH_LIMIT + 1) as u64)
        .read_to_end(&mut bytes)?;
    io::copy(&mut stdout, &mut io::sink())?;
    let status = child.wait()?;
    if !(status.success() || new_file && status.code() == Some(1)) {
        return Err(Error::Git(format!("diff failed for {}", change.path)));
    }
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if text.len() > PATCH_LIMIT {
        let note = "\n[patch truncated at 200 KiB]\n";
        let mut n = PATCH_LIMIT - note.len();
        while !text.is_char_boundary(n) {
            n -= 1;
        }
        text.truncate(n);
        text.push_str(note);
    }
    if text.is_empty() {
        return Ok(None);
    }
    Ok(Some(FileDiff {
        path: change.path.into(),
        status: change.status,
        staged: change.staged,
        additions,
        deletions,
        patch: text,
    }))
}

pub fn base_status(repo: &Path) -> Result<Option<(String, u64)>> {
    let main = list_worktrees(repo)?.into_iter().next();
    let Some(main) = main.filter(|w| w.worktree_path != repo && !w.branch.is_empty()) else {
        return Ok(None);
    };
    let range = format!("HEAD..refs/heads/{}", main.branch);
    let behind = git(repo, &["rev-list", "--count", &range])?.trim().parse()
        .map_err(|_| Error::Git("invalid ahead/behind count".into()))?;
    Ok(Some((main.branch, behind)))
}

pub fn update_operation(repo: &Path) -> Result<Option<&'static str>> {
    let git_dir = git(repo, &["rev-parse", "--absolute-git-dir"])?;
    let git_dir = Path::new(git_dir.trim_end());
    for (path, op) in [("rebase-merge", "rebase"), ("rebase-apply", "rebase"), ("MERGE_HEAD", "merge")] {
        if git_dir.join(path).exists() {
            return Ok(Some(op));
        }
    }
    Ok(None)
}

pub fn update_base(repo: &Path, action: &str) -> Result<String> {
    let operation = update_operation(repo)?;
    if action == "abort" {
        return git(repo, &[operation.ok_or_else(|| Error::Git("no merge or rebase in progress".into()))?, "--abort"]);
    }
    if operation.is_some() || !matches!(action, "merge" | "rebase") {
        return Err(Error::Git("finish or abort the current operation first".into()));
    }
    if !worktree_clean(repo)? {
        return Err(Error::Git("commit or stash worktree changes first".into()));
    }
    let (base, behind) = base_status(repo)?.ok_or_else(|| Error::Git("no base branch".into()))?;
    if behind == 0 {
        return Ok("Already up to date".into());
    }
    let reference = format!("refs/heads/{base}");
    let args = if action == "merge" { vec![action, "--no-edit", &reference] } else { vec![action, &reference] };
    let result = as_user(repo, &args, &|v| std::env::var_os(v));
    match result {
        Err(_) if update_operation(repo)?.is_some() => Ok("Resolve the conflicts to continue".into()),
        result => result,
    }
}

pub fn diff(repo: &Path) -> Result<Vec<FileDiff>> {
    let status = changed_paths(repo)?;
    let mut files = Vec::new();
    let conflicts = git(repo, &["diff", "--name-only", "--diff-filter=U", "-z"])?;
    for change in changes(&status)? {
        validate_file(repo, change.path)?;
        if conflicts.split_terminator('\0').any(|path| path == change.path) {
            files.push(FileDiff {
                path: change.path.into(), status: "conflict", staged: false, additions: 0, deletions: 0,
                patch: read_file(repo, change.path)
                    .unwrap_or_else(|e| format!("Git reports a conflict for this path. {e}")),
            });
        } else if let Some(file) = file_diff(repo, &change)? {
            files.push(file);
        }
    }
    Ok(files)
}

fn validate_file(repo: &Path, path: &str) -> Result<()> {
    let invalid = || Error::Git("expected a file inside the worktree".into());
    let path = Path::new(path);
    if path.as_os_str().is_empty()
        || path
            .components()
            .any(|p| !matches!(p,Component::Normal(n) if !n.eq_ignore_ascii_case(".git")))
    {
        return Err(invalid());
    }
    for parent in path.ancestors().skip(1) {
        if fs::symlink_metadata(repo.join(parent)).is_ok_and(|m| m.is_symlink()) {
            return Err(invalid());
        }
    }
    Ok(())
}

const FILE_LIMIT: u64 = 1024 * 1024;

/// One directory level, as visible to Git.
pub fn files(repo: &Path, dir: &str) -> Result<BTreeMap<String, bool>> {
    list_files(repo, dir, false)
}

/// Regular files in every directory of the Files tree.
pub fn project_files(repo: &Path) -> Result<BTreeMap<String, bool>> {
    list_files(repo, "", true)
}

fn list_files(repo: &Path, dir: &str, recursive: bool) -> Result<BTreeMap<String, bool>> {
    let prefix = if dir.is_empty() {
        String::new()
    } else {
        validate_file(repo, dir)?;
        if !repo.join(dir).symlink_metadata()?.is_dir() {
            return Err(Error::Git("expected a worktree directory".into()));
        }
        format!("{dir}/")
    };
    let mut args = vec!["ls-files", "--cached", "--others", "--exclude-standard", "-z", "--"];
    if !prefix.is_empty() {
        args.push(&prefix);
    }
    let names = git(repo, &args)?;
    let mut entries = BTreeMap::new();
    for path in names.split_terminator('\0') {
        let Some(name) = path.strip_prefix(&prefix) else { continue };
        let (name, directory) = if recursive {
            (name, false)
        } else {
            name.split_once('/').map_or((name, false), |(name, _)| (name, true))
        };
        let item = format!("{prefix}{name}");
        if validate_file(repo, &item).is_ok()
            && repo.join(&item).symlink_metadata().is_ok_and(|m| if directory { m.is_dir() } else { m.is_file() })
        {
            entries.insert(item, directory);
        }
    }
    Ok(entries)
}

pub fn read_file(repo: &Path, path: &str) -> Result<String> {
    validate_file(repo, path)?;
    let path = repo.join(path);
    let metadata = path.symlink_metadata()?;
    if !metadata.is_file() {
        return Err(Error::Git("expected a regular file".into()));
    }
    if metadata.len() > FILE_LIMIT {
        return Err(Error::Git("file exceeds 1 MiB".into()));
    }
    let mut data = Vec::new();
    fs::File::open(path)?.take(FILE_LIMIT + 1).read_to_end(&mut data)?;
    if data.len() as u64 > FILE_LIMIT {
        return Err(Error::Git("file exceeds 1 MiB".into()));
    }
    if data.contains(&0) {
        return Err(Error::Git("binary files cannot be edited".into()));
    }
    String::from_utf8(data).map_err(|_| Error::Git("binary files cannot be edited".into()))
}

pub fn write_file(repo: &Path, path: &str, text: &str) -> Result<()> {
    if text.len() as u64 > FILE_LIMIT {
        return Err(Error::Git("file exceeds 1 MiB".into()));
    }
    if text.contains('\0') {
        return Err(Error::Git("binary files cannot be edited".into()));
    }
    read_file(repo, path)?;
    let target = repo.join(path);
    let parent = target.parent().ok_or_else(|| Error::Git("invalid file path".into()))?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.as_file().set_permissions(target.symlink_metadata()?.permissions())?;
    file.write_all(text.as_bytes())?;
    validate_file(repo, path)?;
    file.persist(target).map_err(|e| e.error)?;
    Ok(())
}

pub fn change_file(repo: &Path, path: &str, action: &str) -> Result<()> {
    validate_file(repo, path)?;
    let status = changed_paths(repo)?;
    let changes = changes(&status)?;
    let change = changes
        .iter()
        .find(|c| c.path == path)
        .ok_or_else(|| Error::Git("expected a changed file".into()))?;
    if repo.join(path).symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Err(Error::Git("expected a changed file".into()));
    }
    let mut args = match action {
        "stage" => vec!["add", "-A", "--"],
        "unstage" => vec!["reset", "-q", "--"],
        "revert" if change.status == "added" => vec!["rm", "-f", "--"],
        "revert" if change.status == "untracked" => vec!["clean", "-f", "--"],
        "revert" => vec!["restore", "--source=HEAD", "--staged", "--worktree", "--"],
        _ => return Err(Error::Git("unknown review action".into())),
    };
    if let Some(old) = change.old {
        validate_file(repo, old)?;
        if action == "revert" && repo.join(old).symlink_metadata().is_ok() {
            return Err(Error::Git("rename source is occupied".into()));
        }
        if action != "stage" {
            args.push(old);
        }
    }
    args.push(path);
    git(repo, &args)?;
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
    fn base_updates_show_conflicts_and_abort() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().canonicalize().unwrap().join("project");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-b", "main"]).unwrap();
        git(&repo, &["config", "user.name", "Test"]).unwrap();
        git(&repo, &["config", "user.email", "test@example.org"]).unwrap();
        let change = |dir: &Path, text| {
            fs::write(dir.join("file"), format!("{text}\n")).unwrap();
            git(dir, &["add", "file"]).unwrap();
            git(dir, &["commit", "-m", text]).unwrap();
        };
        change(&repo, "original");
        let tree = review_worktree(&repo, "topic").unwrap().worktree_path;
        change(&tree, "ours");
        change(&repo, "theirs");
        assert_eq!(base_status(&tree).unwrap(), Some(("main".into(), 1)));
        for op in ["merge", "rebase"] {
            update_base(&tree, op).unwrap();
            assert_eq!(update_operation(&tree).unwrap(), Some(op));
            let files = diff(&tree).unwrap();
            assert_eq!(files[0].status, "conflict");
            assert!(files[0].patch.contains("<<<<<<<") && files[0].patch.contains(">>>>>>>"));
            update_base(&tree, "abort").unwrap();
            assert_eq!(update_operation(&tree).unwrap(), None);
            assert_eq!(fs::read_to_string(tree.join("file")).unwrap(), "ours\n");
        }
    }

    #[test]
    fn review_ignores_repository_fsmonitor() {
        use std::os::unix::fs::PermissionsExt;

        let repo = temp_repo("fsmonitor");
        let script = repo.join(".git/monitor");
        fs::write(&script, "#!/bin/sh\ntouch .git/monitor-ran\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        git(
            &repo,
            &[
                "config",
                "--local",
                "core.fsmonitor",
                script.to_str().unwrap(),
            ],
        )
        .unwrap();
        fs::write(repo.join("sample"), "sample\n").unwrap();
        assert_eq!(diff(&repo).unwrap()[0].path, "sample");
        assert!(!repo.join(".git/monitor-ran").exists());
        fs::remove_dir_all(repo).unwrap();
    }

    #[test]
    fn review_tracks_index_and_worktree() {
        let repo = temp_repo("review");
        for name in ["changed", "deleted", "before"] {
            fs::write(repo.join(name), "old\n").unwrap();
        }
        git(&repo, &["add", "."]).unwrap();
        git(
            &repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-qm",
                "base",
            ],
        )
        .unwrap();
        git(&repo, &["mv", "before", "after"]).unwrap();
        fs::write(repo.join("changed"), "new\n").unwrap();
        fs::remove_file(repo.join("deleted")).unwrap();
        fs::write(repo.join("added"), "added\n").unwrap();
        change_file(&repo, "added", "stage").unwrap();
        fs::write(repo.join("weird [x]\n"), "hello\n").unwrap();
        let files = diff(&repo).unwrap();
        let file = |p: &str| files.iter().find(|f| f.path == p).unwrap();
        assert_eq!(files.len(), 5);
        assert_eq!(
            (
                file("changed").status,
                file("changed").additions,
                file("changed").deletions
            ),
            ("modified", 1, 1)
        );
        assert_eq!(
            (file("after").status, file("after").staged),
            ("renamed", true)
        );
        assert_eq!(
            (file("added").status, file("added").staged),
            ("added", true)
        );
        assert_eq!(
            (file("deleted").status, file("deleted").deletions),
            ("deleted", 1)
        );
        assert_eq!(file("weird [x]\n").status, "untracked");
        assert!(file("weird [x]\n").patch.contains("+hello"));
        change_file(&repo, "changed", "stage").unwrap();
        fs::write(repo.join("changed"), "third\n").unwrap();
        assert!(
            !diff(&repo)
                .unwrap()
                .iter()
                .find(|f| f.path == "changed")
                .unwrap()
                .staged
        );
        change_file(&repo, "added", "unstage").unwrap();
        for p in ["weird [x]\n", "after", "changed", "deleted", "added"] {
            change_file(&repo, p, "revert").unwrap();
        }
        assert!(diff(&repo).unwrap().is_empty());
        assert!(repo.join("before").exists());
        git(&repo, &["rm", "changed"]).unwrap();
        fs::write(repo.join("changed"), "replacement\n").unwrap();
        let files = diff(&repo).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!((files[0].status, files[0].staged), ("modified", false));
        assert!(files[0].patch.contains("-old") && files[0].patch.contains("+replacement"));
        change_file(&repo, "changed", "revert").unwrap();
        fs::write(repo.join("big"), "x".repeat(PATCH_LIMIT + 10)).unwrap();
        let patch = &diff(&repo).unwrap()[0].patch;
        assert!(patch.len() <= PATCH_LIMIT && patch.ends_with("[patch truncated at 200 KiB]\n"));
        for p in [
            "../other",
            "/tmp/file",
            ".git/config",
            "big/../big",
            "*",
            ".",
            ":(glob)*",
        ] {
            assert!(change_file(&repo, p, "revert").is_err());
        }
        std::os::unix::fs::symlink(repo.parent().unwrap(), repo.join("outside")).unwrap();
        assert!(validate_file(&repo, "outside/file").is_err());
        fs::remove_dir_all(repo).unwrap();
    }

    #[test]
    fn has_remote_needs_a_configured_remote() {
        let repo = temp_repo("remote");
        assert!(!has_remote(&repo));
        git(&repo, &["remote", "add", "origin", "https://example.invalid/r.git"]).unwrap();
        assert!(has_remote(&repo));
    }

    #[test]
    fn review_before_first_commit() {
        let repo = temp_repo("unborn");
        git(&repo, &["checkout", "--orphan", "new"]).unwrap();
        fs::write(repo.join("file"), "first\n").unwrap();
        change_file(&repo, "file", "stage").unwrap();
        assert!(diff(&repo).unwrap()[0].staged);
        change_file(&repo, "file", "unstage").unwrap();
        assert_eq!(diff(&repo).unwrap()[0].status, "untracked");
        change_file(&repo, "file", "stage").unwrap();
        change_file(&repo, "file", "revert").unwrap();
        assert!(diff(&repo).unwrap().is_empty());
        fs::remove_dir_all(repo).unwrap();
    }

    #[test]
    fn new_worktree_uses_validated_branch() {
        let repo = temp_repo("review-wt").canonicalize().unwrap();
        for branch in ["../escape", "/tmp/escape", "-option", "bad..name"] {
            assert!(review_worktree(&repo, branch).is_err());
        }
        let ws = review_worktree(&repo, "topic/nested").unwrap();
        assert_eq!(
            ws.worktree_path,
            repo.with_file_name(format!(
                "{}-worktrees",
                repo.file_name().unwrap().to_str().unwrap()
            ))
            .join("topic/nested")
        );
        assert_eq!(
            git(&ws.worktree_path, &["branch", "--show-current"]).unwrap(),
            "topic/nested\n"
        );
        remove_worktree(&repo, &ws.worktree_path).unwrap();
        fs::remove_dir_all(repo).unwrap();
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
    #[test]
    fn commit_respects_staging_then_stages_all_when_empty() {
        let dir = temp_repo("commit-staged");
        let repo = dir.as_path();
        git(repo, &["config", "user.name", "Lekk"]).unwrap();
        git(repo, &["config", "user.email", "lekk@example.invalid"]).unwrap();
        fs::write(repo.join("a"), "a").unwrap();
        fs::write(repo.join("b"), "b").unwrap();
        git(repo, &["add", "--", "a"]).unwrap();
        commit(repo, "first").unwrap();
        assert_eq!(git(repo, &["ls-tree", "--name-only", "HEAD"]).unwrap(), "a\n");
        commit(repo, "second").unwrap();
        assert_eq!(git(repo, &["ls-tree", "--name-only", "HEAD"]).unwrap(), "a\nb\n");
        assert!(commit(repo, " ").is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn commit_takes_the_author_from_the_users_global_config() {
        let dir = temp_repo("commit-identity");
        let global = dir.with_extension("gitconfig");
        fs::write(&global, "[user]\n\tname = Global Person\n\temail = global@example.invalid\n").unwrap();
        fs::write(dir.join("a"), "a").unwrap();
        let env = |var: &str| match var {
            "GIT_CONFIG_GLOBAL" => Some(global.clone().into_os_string()),
            "GIT_CONFIG_NOSYSTEM" => Some("1".into()),
            _ => None,
        };
        commit_as(&dir, "first", &env).unwrap();
        assert_eq!(git(&dir, &["log", "-1", "--format=%an <%ae>"]).unwrap(), "Global Person <global@example.invalid>\n");
        fs::remove_dir_all(dir).unwrap();
        fs::remove_file(global).unwrap();
    }

    #[test]
    fn file_browser_is_shallow_and_ignores_unsafe_or_binary_entries() {
        use std::os::unix::fs::symlink;
        let repo = temp_repo("files");
        fs::create_dir(repo.join("dir")).unwrap();
        fs::write(repo.join("dir/a"), "old").unwrap();
        fs::write(repo.join("dir/ignored"), "hidden").unwrap();
        fs::write(repo.join(".gitignore"), "ignored\n").unwrap();
        fs::write(repo.join("binary"), [0]).unwrap();
        fs::write(repo.join("big"), vec![b'x'; FILE_LIMIT as usize + 1]).unwrap();
        symlink(repo.join("dir"), repo.join("link")).unwrap();
        assert_eq!(files(&repo, "").unwrap().get("dir"), Some(&true));
        assert!(!files(&repo, "").unwrap().contains_key("link"));
        assert_eq!(files(&repo, "dir").unwrap().into_keys().collect::<Vec<_>>(), ["dir/a"]);
        assert!(read_file(&repo, "link/a").is_err());
        assert!(read_file(&repo, "binary").is_err());
        assert!(write_file(&repo, "big", "").is_err());
        write_file(&repo, "dir/a", "new").unwrap();
        assert_eq!(read_file(&repo, "dir/a").unwrap(), "new");
        fs::remove_dir_all(repo).unwrap();
    }

}
