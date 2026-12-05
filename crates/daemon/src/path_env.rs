//! PATH for agent programs. A daemon started from a GUI or a minimal env lacks the login PATH,
//! so a program in `~/.local/bin` is not found.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const LOGIN_PATH_TIMEOUT: Duration = Duration::from_secs(5);
const MARKER: &str = "LEKK_PATH=";

/// True when `program` is an executable file on `path`. A name with `/` is checked as given.
pub fn on_path(program: &str, path: &str) -> bool {
    resolve(program, path).is_some()
}

/// The executable file `program` runs on `path`, symlinks followed. A name with `/` is taken as given.
pub fn resolve(program: &str, path: &str) -> Option<PathBuf> {
    let found = if program.contains('/') {
        Some(PathBuf::from(program)).filter(|p| is_executable(p))
    } else {
        std::env::split_paths(path).map(|dir| dir.join(program)).find(|p| is_executable(p))
    };
    found?.canonicalize().ok()
}

fn is_executable(p: &Path) -> bool {
    fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Fail with "`program` not found on PATH" unless `program` resolves on the current PATH.
pub fn require(program: &str) -> Result<(), String> {
    let path = std::env::var("PATH").unwrap_or_default();
    if on_path(program, &path) {
        Ok(())
    } else {
        Err(format!("{program} not found on PATH"))
    }
}

/// PATH for agent programs: `current` when every program is on it, else the login shell's PATH, else `current`.
pub fn agent_path(
    programs: &[&str],
    current: &str,
    login_shell: impl FnOnce() -> Option<String>,
) -> String {
    if programs.iter().all(|p| on_path(p, current)) {
        return current.to_string();
    }
    login_shell().unwrap_or_else(|| current.to_string())
}

/// PATH printed by `$SHELL -lic`, read within 5 s. `None` when `$SHELL` is unset, the shell fails or it times out.
pub fn login_shell_path() -> Option<String> {
    let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty())?;
    let (tx, rx) = mpsc::channel();
    // ponytail: on timeout the shell thread is left running until the shell exits.
    std::thread::spawn(move || {
        let out = Command::new(shell)
            .args(["-lic", r#"printf '\nLEKK_PATH=%s\n' "$PATH""#])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();
        let _ = tx.send(out);
    });
    let out = rx.recv_timeout(LOGIN_PATH_TIMEOUT).ok()?.ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8(out.stdout).ok()?;
    stdout
        .lines()
        .find_map(|line| line.strip_prefix(MARKER))
        .filter(|p| !p.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::Permissions;
    use std::path::PathBuf;

    #[test]
    fn agent_path_falls_back_to_login_shell() {
        let dir: PathBuf =
            std::env::temp_dir().join(format!("lekk-path-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("claude");
        fs::write(&exe, "").unwrap();
        fs::set_permissions(&exe, Permissions::from_mode(0o700)).unwrap();
        let found = dir.to_string_lossy().into_owned();

        // On the current PATH: keep it and do not ask the login shell.
        let kept = agent_path(&["claude"], &found, || -> Option<String> { panic!("unused") });
        assert_eq!(kept, found);
        // Missing now, present in the login shell PATH: use the login PATH.
        assert_eq!(agent_path(&["claude"], "/usr/bin:/bin", || Some(found.clone())), found);
        // One kind missing from the current PATH is enough to ask the login shell.
        assert_eq!(agent_path(&["claude", "codex"], &found, || Some("/login".into())), "/login");
        // Missing everywhere: keep the current PATH.
        assert_eq!(agent_path(&["claude"], "/usr/bin:/bin", || None), "/usr/bin:/bin");
        // A non-executable file does not count.
        fs::set_permissions(&exe, Permissions::from_mode(0o600)).unwrap();
        assert!(!on_path("claude", &found));
        fs::remove_dir_all(dir).unwrap();
    }
}
