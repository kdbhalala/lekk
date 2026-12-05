//! Folder trust for task workers, so a worker never stops at the CLI's "trust this folder?" menu.
//! Lekk adds the trust before the worker starts and removes it when the worker exits,
//! only when it was not already there.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use serde_json::{json, Value};

/// One trust entry Lekk added, to remove later.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Grant {
    pub file: PathBuf,
    pub folder: String,
    pub kind: String,
}

/// One read, change and write of a trust file at a time.
static LOCK: Mutex<()> = Mutex::new(());

/// Trust `folder` for `kind`. `None` when the kind has no trust file, the folder is already trusted,
/// or it is not a Git worktree root: never `/`, the home folder or a folder above it.
pub(crate) fn grant(kind: &str, folder: &Path, record: Record<'_>) -> io::Result<Option<Grant>> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if !trustable(folder, home.as_deref()) {
        return Ok(None);
    }
    let folder = folder.to_string_lossy().into_owned();
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    match kind {
        "claude" => claude_file().map_or(Ok(None), |file| grant_claude(file, folder, record)),
        "codex" => crate::codex::home().map_or(Ok(None), |home| grant_codex(home.join("config.toml"), folder, record)),
        "agy" => std::env::var_os("AGY_HOME").filter(|d| !d.is_empty()).map(PathBuf::from)
            .or_else(|| home.map(|h| h.join(".gemini/antigravity-cli")))
            .map_or(Ok(None), |dir| grant_agy(dir.join("settings.json"), folder, record)),
        _ => Ok(None),
    }
}

/// Only a Git worktree root (`.git` file or folder) that is not the home folder or above it.
fn trustable(folder: &Path, home: Option<&Path>) -> bool {
    folder.is_absolute() && folder.parent().is_some() && folder.join(".git").exists()
        && home.is_none_or(|home| !home.starts_with(folder))
}

/// Remove a trust entry this daemon added.
pub(crate) fn revoke(grant: &Grant) -> io::Result<()> {
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let text = match fs::read_to_string(&grant.file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    let next = if grant.kind == "codex" {
        text.replace(&codex_block(&grant.folder), "")
    } else {
        let mut config: Value = serde_json::from_str(&text).map_err(io::Error::other)?;
        match grant.kind.as_str() {
            "agy" => {
                let Some(folders) = config["trustedWorkspaces"].as_array_mut() else { return Ok(()) };
                folders.retain(|path| path.as_str() != Some(&grant.folder));
            }
            "claude" => {
                let Some(project) = config["projects"].get_mut(&grant.folder).and_then(Value::as_object_mut) else {
                    return Ok(());
                };
                project.remove("hasTrustDialogAccepted");
                if project.is_empty() {
                    config["projects"].as_object_mut().map(|p| p.remove(&grant.folder));
                }
            }
            _ => return Err(io::Error::other("unknown trust grant kind")),
        }
        serde_json::to_string_pretty(&config).map_err(io::Error::other)?
    };
    if next != text { write_atomic(&grant.file, &next) } else { Ok(()) }
}

/// Claude Code's settings file: `$CLAUDE_CONFIG_DIR/.claude.json`, else `~/.claude.json`.
fn claude_file() -> Option<PathBuf> {
    let dir = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty())
        .or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(dir).join(".claude.json"))
}

type Record<'a> = &'a dyn Fn(&Grant, bool) -> io::Result<()>;

fn grant_claude(file: PathBuf, folder: String, record: Record<'_>) -> io::Result<Option<Grant>> {
    let mut config: Value = match fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str(&text).map_err(io::Error::other)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(e),
    };
    if !config.is_object() || !(config["projects"].is_null() || config["projects"].is_object()) {
        return Err(io::Error::other("unexpected Claude settings shape"));
    }
    let project = &mut config["projects"][&folder];
    let grant = Grant { file, folder, kind: "claude".into() };
    if project["hasTrustDialogAccepted"] == true {
        record(&grant, false)?;
        return Ok(None);
    }
    if !project.is_object() {
        *project = json!({});
    }
    project["hasTrustDialogAccepted"] = json!(true);
    let text = serde_json::to_string_pretty(&config).map_err(io::Error::other)?;
    record(&grant, true)?;
    write_atomic(&grant.file, &text)?;
    Ok(Some(grant))
}

fn grant_agy(file: PathBuf, folder: String, record: Record<'_>) -> io::Result<Option<Grant>> {
    let mut config: Value = match fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str(&text).map_err(io::Error::other)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(e),
    };
    if !config.is_object() {
        return Err(io::Error::other("unexpected Antigravity settings shape"));
    }
    let folders = &mut config["trustedWorkspaces"];
    if folders.is_null() {
        *folders = json!([]);
    }
    let folders = folders.as_array_mut().ok_or_else(|| io::Error::other("unexpected trustedWorkspaces shape"))?;
    let grant = Grant { file, folder, kind: "agy".into() };
    if folders.iter().any(|path| path.as_str() == Some(&grant.folder)) {
        record(&grant, false)?;
        return Ok(None);
    }
    folders.push(json!(grant.folder));
    let text = serde_json::to_string_pretty(&config).map_err(io::Error::other)?;
    if let Some(dir) = grant.file.parent() {
        fs::create_dir_all(dir)?;
    }
    record(&grant, true)?;
    write_atomic(&grant.file, &text)?;
    Ok(Some(grant))
}

/// The TOML table Lekk appends. A folder with a quote, backslash or control char is not trusted.
fn codex_block(folder: &str) -> String {
    format!("\n[projects.\"{folder}\"]\ntrust_level = \"trusted\"\n")
}

fn grant_codex(file: PathBuf, folder: String, record: Record<'_>) -> io::Result<Option<Grant>> {
    if folder.contains(['"', '\\']) || folder.chars().any(char::is_control) {
        return Ok(None);
    }
    let text = match fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let grant = Grant { file, folder, kind: "codex".into() };
    let folder = &grant.folder;
    // ponytail: a table header for this folder in any form means the owner decided; leave it.
    if text.contains(&format!("[projects.\"{folder}\"]")) || text.contains(&format!("[projects.'{folder}']")) {
        record(&grant, false)?;
        return Ok(None);
    }
    if let Some(dir) = grant.file.parent() {
        fs::create_dir_all(dir)?;
    }
    record(&grant, true)?;
    write_atomic(&grant.file, &(text + &codex_block(folder)))?;
    Ok(Some(grant))
}

/// Write through a new private temp file, keep the old file's mode, then rename over it.
fn write_atomic(file: &Path, text: &str) -> io::Result<()> {
    static N: AtomicU64 = AtomicU64::new(0);
    let tmp = file.with_extension(format!("lekk-{}-{}.tmp", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let mut out = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    let written = out.write_all(text.as_bytes()).and_then(|()| match fs::metadata(file) {
        Ok(old) => out.set_permissions(fs::Permissions::from_mode(old.permissions().mode() & 0o777)),
        Err(_) => Ok(()),
    });
    if let Err(e) = written.and_then(|()| fs::rename(&tmp, file)) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lekk-trust-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn claude_trust_is_added_then_removed_and_keeps_other_settings() {
        let file = dir("claude").join(".claude.json");
        fs::write(&file, r#"{"theme":"dark","projects":{"/w":{"allowedTools":["x"]},"/t":{"hasTrustDialogAccepted":true}}}"#).unwrap();
        let g = grant_claude(file.clone(), "/w".into(), &|_, _| Ok(())).unwrap().unwrap();
        let v: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(v["projects"]["/w"]["hasTrustDialogAccepted"], true);
        assert_eq!(grant_claude(file.clone(), "/t".into(), &|_, _| Ok(())).unwrap(), None, "already trusted stays");
        let fresh = grant_claude(file.clone(), "/new".into(), &|_, _| Ok(())).unwrap().unwrap();
        revoke(&g).unwrap();
        revoke(&fresh).unwrap();
        let v: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(v, json!({"theme":"dark","projects":{"/w":{"allowedTools":["x"]},"/t":{"hasTrustDialogAccepted":true}}}));
    }

    #[test]
    fn antigravity_revoke_leaves_existing_trust_in_place() {
        let file = dir("agy").join("settings.json");
        fs::write(&file, r#"{"trustedWorkspaces":["/existing"],"theme":"dark"}"#).unwrap();
        let g = grant_agy(file.clone(), "/new".into(), &|_, new| {
            assert!(new);
            Ok(())
        }).unwrap().unwrap();
        assert!(fs::read_to_string(&file).unwrap().contains("/new"));
        revoke(&g).unwrap();
        let config: Value = serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap();
        assert_eq!(config, json!({"trustedWorkspaces":["/existing"],"theme":"dark"}));
    }

    #[test]
    fn only_git_roots_below_home_are_trusted() {
        let d = dir("roots");
        let repo = d.join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        assert!(trustable(&repo, Some(Path::new("/Users/me"))));
        assert!(!trustable(&d, Some(Path::new("/Users/me"))), "no .git");
        assert!(!trustable(&repo, Some(&repo.join("home"))), "above home");
        assert!(!trustable(&repo, Some(&repo)), "home itself");
        assert!(!trustable(Path::new("/"), None));
    }

    #[test]
    fn rewrite_keeps_a_private_mode() {
        let file = dir("mode").join(".claude.json");
        fs::write(&file, "{}").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        grant_claude(file.clone(), "/w".into(), &|_, _| Ok(())).unwrap();
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn codex_trust_block_is_appended_once_and_removed() {
        let file = dir("codex").join("config.toml");
        fs::write(&file, "model = \"o3\"\n").unwrap();
        let g = grant_codex(file.clone(), "/w".into(), &|_, _| Ok(())).unwrap().unwrap();
        assert!(fs::read_to_string(&file).unwrap().contains("[projects.\"/w\"]\ntrust_level = \"trusted\""));
        assert_eq!(grant_codex(file.clone(), "/w".into(), &|_, _| Ok(())).unwrap(), None);
        assert_eq!(grant_codex(file.clone(), "/a\"b".into(), &|_, _| Ok(())).unwrap(), None);
        revoke(&g).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "model = \"o3\"\n");
    }
}
